// SPDX-License-Identifier: GPL-3.0-only
//! Crypto host functions for plugins. Same contract as Nuvio's CryptoBridge
//! (binary data travels as hex strings); implemented with RustCrypto.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};

pub type CryptoResult<T> = Result<T, String>;

fn token(alg: &str) -> String {
    alg.to_uppercase().replace(['-', '_', '/', ' '], "")
}

pub fn hex_to_bytes(s: &str) -> Vec<u8> {
    hex::decode(s.trim()).unwrap_or_default()
}

pub fn random(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len.min(1 << 20)];
    let _ = getrandom::fill(&mut buf);
    buf
}

pub fn digest(alg: &str, data: &[u8]) -> CryptoResult<Vec<u8>> {
    use sha2::Digest;
    Ok(match token(alg).as_str() {
        "MD5" => md5::Md5::digest(data).to_vec(),
        "SHA1" => sha1::Sha1::digest(data).to_vec(),
        "SHA256" => sha2::Sha256::digest(data).to_vec(),
        "SHA384" => sha2::Sha384::digest(data).to_vec(),
        "SHA512" => sha2::Sha512::digest(data).to_vec(),
        _ => return Err(format!("Unsupported digest algorithm: {alg}")),
    })
}

pub fn hmac(alg: &str, key: &[u8], data: &[u8]) -> CryptoResult<Vec<u8>> {
    macro_rules! run {
        ($h:ty) => {{
            let mut mac = <Hmac<$h>>::new_from_slice(key).map_err(|e| e.to_string())?;
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }};
    }
    let t = token(alg);
    Ok(match t.trim_start_matches("HMAC") {
        "MD5" => run!(md5::Md5),
        "SHA1" => run!(sha1::Sha1),
        "SHA256" => run!(sha2::Sha256),
        "SHA384" => run!(sha2::Sha384),
        "SHA512" => run!(sha2::Sha512),
        _ => return Err(format!("Unsupported HMAC algorithm: {alg}")),
    })
}

pub fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32, key_bits: u32, alg: &str) -> CryptoResult<Vec<u8>> {
    if iterations == 0 || key_bits == 0 || key_bits % 8 != 0 {
        return Err("PBKDF2: invalid iterations or key size".into());
    }
    let mut out = vec![0u8; (key_bits / 8) as usize];
    match token(alg).trim_start_matches("HMAC") {
        "MD5" => pbkdf2::pbkdf2_hmac::<md5::Md5>(password, salt, iterations, &mut out),
        "SHA1" => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, salt, iterations, &mut out),
        "SHA256" => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, &mut out),
        "SHA384" => pbkdf2::pbkdf2_hmac::<sha2::Sha384>(password, salt, iterations, &mut out),
        "SHA512" => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password, salt, iterations, &mut out),
        _ => return Err(format!("Unsupported PBKDF2 algorithm: {alg}")),
    }
    Ok(out)
}

enum AesMode {
    Gcm,
    Ecb { pad: bool },
    Cbc { pad: bool },
}

fn aes_mode(mode: &str) -> AesMode {
    let t = token(mode);
    let pad = !t.contains("NOPADDING");
    if t.contains("GCM") {
        AesMode::Gcm
    } else if t.contains("ECB") {
        AesMode::Ecb { pad }
    } else {
        AesMode::Cbc { pad }
    }
}

pub fn aes(encrypt: bool, mode: &str, key: &[u8], iv: &[u8], data: &[u8]) -> CryptoResult<Vec<u8>> {
    use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit, block_padding};
    if ![16, 24, 32].contains(&key.len()) {
        return Err("AES key must be 16, 24, or 32 bytes".into());
    }
    let mode = aes_mode(mode);
    if !matches!(mode, AesMode::Ecb { .. }) && iv.is_empty() {
        return Err("AES mode requires an IV".into());
    }

    macro_rules! cbc {
        ($aes:ty, $pad:expr) => {{
            if encrypt {
                let c = cbc::Encryptor::<$aes>::new_from_slices(key, iv).map_err(|e| e.to_string())?;
                Ok(if $pad {
                    c.encrypt_padded_vec_mut::<block_padding::Pkcs7>(data)
                } else {
                    c.encrypt_padded_vec_mut::<block_padding::NoPadding>(data)
                })
            } else {
                let c = cbc::Decryptor::<$aes>::new_from_slices(key, iv).map_err(|e| e.to_string())?;
                if $pad {
                    c.decrypt_padded_vec_mut::<block_padding::Pkcs7>(data)
                } else {
                    c.decrypt_padded_vec_mut::<block_padding::NoPadding>(data)
                }
                .map_err(|e| e.to_string())
            }
        }};
    }
    macro_rules! ecb {
        ($aes:ty, $pad:expr) => {{
            if encrypt {
                let c = ecb::Encryptor::<$aes>::new_from_slice(key).map_err(|e| e.to_string())?;
                Ok(if $pad {
                    c.encrypt_padded_vec_mut::<block_padding::Pkcs7>(data)
                } else {
                    c.encrypt_padded_vec_mut::<block_padding::NoPadding>(data)
                })
            } else {
                let c = ecb::Decryptor::<$aes>::new_from_slice(key).map_err(|e| e.to_string())?;
                if $pad {
                    c.decrypt_padded_vec_mut::<block_padding::Pkcs7>(data)
                } else {
                    c.decrypt_padded_vec_mut::<block_padding::NoPadding>(data)
                }
                .map_err(|e| e.to_string())
            }
        }};
    }
    macro_rules! gcm {
        ($aes:ty) => {{
            use aes_gcm::aead::Aead;
            if iv.len() != 12 {
                return Err("AES-GCM: only 12-byte IVs are supported".into());
            }
            let c = aes_gcm::AesGcm::<$aes, aes_gcm::aead::consts::U12>::new_from_slice(key)
                .map_err(|e| e.to_string())?;
            let nonce = aes_gcm::Nonce::from_slice(iv);
            if encrypt { c.encrypt(nonce, data) } else { c.decrypt(nonce, data) }
                .map_err(|_| "AES-GCM: authentication failed".to_string())
        }};
    }
    macro_rules! by_key {
        ($m:ident $(, $pad:expr)?) => {
            match key.len() {
                16 => $m!(aes::Aes128 $(, $pad)?),
                24 => $m!(aes::Aes192 $(, $pad)?),
                _ => $m!(aes::Aes256 $(, $pad)?),
            }
        };
    }
    match mode {
        AesMode::Gcm => by_key!(gcm),
        AesMode::Ecb { pad } => by_key!(ecb, pad),
        AesMode::Cbc { pad } => by_key!(cbc, pad),
    }
}

// ---- legacy string bridges ----

pub fn base64_encode(s: &str) -> String {
    STANDARD.encode(s.as_bytes())
}

pub fn base64_decode(s: &str) -> String {
    let mut n: String = s.chars().filter(|c| !c.is_whitespace()).map(|c| match c {
        '-' => '+',
        '_' => '/',
        c => c,
    }).collect();
    while n.len() % 4 != 0 {
        n.push('=');
    }
    STANDARD
        .decode(n.as_bytes())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}
