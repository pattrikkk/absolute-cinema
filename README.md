# AbsoluteCinema

Desktopový mediálny prehrávač zameraný na plynulosť: **Rust + [Slint](https://slint.dev) + [libmpv](https://mpv.io)**.
Katalógy a zdroje prichádzajú cez otvorený Stremio addon protokol a cez JavaScript pluginy
kompatibilné s Nuviom. Prehráva sa cez mpv a video aj UI sa vykresľujú v jednej OpenGL scéne
(bez webview, bez druhého okna).

AbsoluteCinema neobsahuje žiadny obsah ani zdroje. Predvolene je nainštalovaný iba verejný
metadátový addon Cinemeta; addony a pluginy so zdrojmi si používateľ pridáva sám.

> Stav: **raná verzia**. Funguje prehliadanie (hero banner a rady katalógov), vyhľadávanie,
> detail so sériami a epizódami, zdroje z addonov a pluginov a prehrávanie s HTTP hlavičkami
> a titulkami. Knižnica, pokračovanie v pozeraní a synchronizácia (Trakt/Simkl) zatiaľ chýbajú.

## Architektúra

| Vrstva | Súbor | Poznámka |
|---|---|---|
| UI | `ui/app.slint` | Domov/Filmy/Seriály, vyhľadávanie, detail, nastavenia, prehrávač, HUD (F3) |
| Prehliadanie | `src/home.rs` | Rady z katalógov všetkých addonov; plagáty a ďalšie strany sa načítavajú len pre to, čo je v zábere |
| Detail | `src/details.rs` | Metadáta, série, epizódy, zoznam zdrojov dopĺňaný priebežne |
| Addony | `src/addons.rs` | Stremio addon protokol: manifest, katalógy, meta, streamy |
| Pluginy | `src/plugins/` | Repozitáre scraperov, QuickJS runtime, `fetch`, krypto, DOM (cheerio) |
| Zdroje | `src/sources.rs` | Paralelne pýta addony a spúšťa pluginy (max. 6 naraz), každý výsledok hneď posiela do UI |
| Nastavenia | `src/store.rs`, `src/settings_page.rs` | `%APPDATA%\AbsoluteCinema\settings.json`, kód pluginov v `plugins\` |
| Obrázky | `src/images.rs` | Sťahovanie, cache na disku, dekódovanie a zmenšenie na pracovných vláknach |
| mpv / video | `src/mpv.rs`, `src/video.rs` | libmpv za behu; render API kreslí do back buffera Slintu pod UI |
| Meranie | `src/perf.rs` | Časovanie snímok, HUD, log zásekov v smoke teste |

UI vlákno nikdy nedekóduje obrázky ani nečaká na sieť, mpv alebo plugin.

## Pluginy

Pluginy sú JavaScript scrapery vo formáte Nuvio repozitárov: `manifest.json` so zoznamom
`scrapers`, každý súbor exportuje `getStreams(tmdbId, mediaType, season, episode)`. Bežia
v QuickJS (rquickjs), každý vo vlastnom runtime s limitom pamäte, časovým limitom 45 s
a zrušením pri odchode zo stránky. K dispozícii majú `fetch`, `URL`, `CryptoJS`
(MD5/SHA/HMAC/PBKDF2/AES), `cheerio`, časovače, `SCRAPER_SETTINGS` a `TMDB_API_KEY`.
JS vrstva (`src/plugins/polyfill.js`, `call.js`) je prevzatá z Nuvia; natívne funkcie sú
napísané v Ruste.

Zatiaľ nie je podporované: nastavenia jednotlivých pluginov (`onSettings`), RSA/ECDSA podpisy
v krypto API a torrentové (`infoHash`) zdroje.

## Build

Potrebuješ Rust (stable, MSVC toolchain na Windows) a `libmpv-2.dll` (napr. z
[mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases), balík `mpv-dev`).

```powershell
copy .cargo\config.example.toml .cargo\config.toml   # a uprav cestu k libmpv-2.dll
cargo run --release
cargo test --release
```

V zabalenej verzii stačí položiť `libmpv-2.dll` vedľa `AbsoluteCinema.exe`.

## Premenné prostredia

| Premenná | Význam |
|---|---|
| `ACINEMA_LIBMPV` | Cesta k `libmpv-2.dll` (inak sa hľadá vedľa `AbsoluteCinema.exe`) |
| `ACINEMA_HUD` | Zapne výkonový HUD hneď po štarte |
| `ACINEMA_SMOKE` | Automatický test: posúva domovskú obrazovku, otvorí titul, prehrá ukážku, pretáča, loguje výkon a záseky, skončí |
| `ACINEMA_START` | `details`, `settings` alebo `scrolled`: po štarte otvorí danú obrazovku (pre vývoj) |
| `ACINEMA_PLUGIN_LOG` | Vypisuje `console.log` pluginov a chyby ich JS úloh |
| `ACINEMA_VSYNC=dwm` | Časovanie snímok podľa kompozítora (`DwmFlush`) namiesto vsyncu ovládača |

## Ovládanie prehrávača

Medzerník / K: pauza · ←/→: ±10 s · ↑/↓: hlasitosť · F alebo F11: celá obrazovka ·
Esc: ukončiť celú obrazovku / späť · dvojklik: celá obrazovka · F3: HUD.

## Výkon (smoke test, Windows, viditeľné okno)

Prvá snímka ~0,75 s po štarte (s teplou cache). Posúvanie domovskej obrazovky bez zásekov
(najdlhšia snímka 5 – 11 ms), video zamknuté na frekvenciu displeja (62 FPS), render UI + videa
~1 ms na snímku. RAM ~200 MB pri prehliadaní, ~500 – 600 MB počas videa (väčšinu tvorí
vyrovnávacia pamäť mpv).

## Známe obmedzenia

- Pár sekúnd po skoku vo videe sa objavilo ojedinelé zaseknutie (~150 ms); príčina ešte nie je známa.
- Pri zapnutom vsyncu ovládača sa obrazovky bez videa počas animácie kreslia rýchlejšie, než je
  frekvencia displeja (ovládač ich nesynchronizuje); nespôsobuje to záseky, len zbytočnú prácu GPU.
- Pri prvom spustení videa môže byť jednorazový zásek (kompilácia shaderov mpv).
- `libmpv-2.dll` nie je súčasťou repozitára.

## Licencia

[GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

Projekt je inšpirovaný aplikáciou [Nuvio Desktop](https://github.com/NuvioMedia/NuvioDesktop)
(GPL-3.0). Kód prevzatý alebo preložený z nej je v hlavičke súboru označený zdrojom
(repozitár, cesta, commit) a autorstvom pôvodných autorov: týka sa to `src/plugins/polyfill.js`
a `src/plugins/call.js`; formát plugin repozitárov a správanie natívnych funkcií v
`src/plugins/` sa riadi Nuviom. AbsoluteCinema nepoužíva značku, logá, backend ani API kľúče Nuvia.
