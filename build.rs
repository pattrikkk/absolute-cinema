// SPDX-License-Identifier: GPL-3.0-only
fn main() {
    // Slovak is the source language; translations/<lang>/LC_MESSAGES/absolute-cinema.po
    // holds the others (see src/i18n.rs).
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI failed to compile");
    println!("cargo:rerun-if-changed=translations");
}
