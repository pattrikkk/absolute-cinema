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
| Dizajn | `ui/tokens.slint`, `ui/components.slint` | Material 3 Expressive: tokeny (farby, typografia, tvary, pohyb) a vlastné komponenty |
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

ZIP v [releasoch](https://github.com/pattrikkk/absolute-cinema/releases) už `libmpv-2.dll` obsahuje (oficiálny build mpv, pozri `THIRD-PARTY.md`): stačí ho rozbaliť a spustiť `AbsoluteCinema.exe`.

## Dizajn (Material 3 Expressive)

UI používa Material 3 s Expressive prvkami. Obrazovky berú farby, typografiu, tvary a pohyb
len zo sémantických tokenov v `ui/tokens.slint`. Komponenty v `ui/components.slint` majú stavy
hover, stlačenie, fokus z klávesnice, vypnuté a načítavanie, prístupné mená a ciele aspoň 48 px.

- **Farby:** tmavá aj svetlá schéma („tonal spot“ zo semienka #8b6cff). Každá dvojica popredia
  a pozadia má kontrast aspoň 4,5 : 1. Prehrávač je vždy tmavý, lebo leží na videu.
- **Kde je Expressive:**
  - **Domov:** hlavná akcia je veľké tlačidlo, ktorého rohy sa pri stlačení zhranatia.
  - **Navigačná lišta:** M3 Expressive navigation rail (96 px). Hore je FAB hľadania:
    zaoblený štvorec, ktorý sa pri otvorenom hľadaní zmení na kruh. Rozbaľovanie lišty
    (220 px s textami) je v kóde pripravené, tlačidlo menu je zatiaľ skryté.
  - **Baner:** pozadie banera pokračuje pod ďalším radom, takže „Pokračovať v pozeraní“
    začína na jeho vyblednutom spodku, bez prázdneho miesta.
  - **Katalóg:** rady plagátov v zaoblenej maske (28 px). Šírka položiek sa vždy vypočíta
    tak, aby sa do radu zmestil celý počet, a šípky posúvajú o celé strany, takže na okraji
    nie je nikdy orezaná položka.
  - **Pokračovať v pozeraní:** rad širokých kariet pod banerom s Expressive priebehom
    (indikátor, medzera, dráha), časom do konca a značkou „Ďalšia epizóda“. Pravý klik alebo ⋮
    otvorí Expressive menu v dvoch skupinách: pokračovať / od začiatku / detail a označiť
    ako videné / odstrániť (so Späť).
  - **Snímka, kde si skončil:** pri odchode z prehrávača sa uloží snímka videa z tej chvíle
    (1280 × 720 JPEG v cache) a karta ju ukazuje. Bez nej karta ukáže obrázok epizódy
    (aj pri importovanej histórii, cez Cinemeta), potom pozadie titulu a plagát.
  - **Pokračovanie jedným klikom:** história si pamätá stream, z ktorého sa pozeralo (adresa,
    hlavičky, titulky; len lokálne v `history.json`). Klik na kartu ho spustí rovno na
    uloženej pozícii: snímka z karty sa pružne zväčší cez celé okno a keď video beží, plynulo
    zmizne. Ak stream už nefunguje (odkazy expirujú), otvorí sa detail na tej epizóde.
  - **Hľadanie:** tlačidlo v lište, `/` alebo Ctrl+K otvorí panel s poľom, ktorý sa
    s pružinou rozšíri o výsledky už počas písania (plagát, názov, rok, typ; zo všetkých
    katalógov s hľadaním). Šípky vyberajú, Enter otvorí výber alebo celú stránku výsledkov.
  - **Stlačenie:** všetky tlačidlá, riadky a karty majú ripple: tvar prvku narastie z miesta
    kliknutia a vybledne. Vždy zostane vnútri tvaru (orezanie v Slinte nerešpektuje
    zaoblené rohy, preto to nie je orezaný kruh).
  - **Prehrávač:** pod tenkým posuvníkom sú ovládacie prvky v pilulkách. Vľavo je široké
    svetlé play/pause tlačidlo (pri pauze okrúhle, pri prehrávaní hranatejšie, mení sa aj
    ikona a názov), ±10 s a čas. Vpravo je zvuk, zvuková stopa, titulky, rýchlosť a celá
    obrazovka.
  - **Hlasitosť:** panel nad pravou pilulkou s hrubým Expressive sliderom (16 px dráha,
    úzka rukoväť s medzerou, bod na konci). Ukáže sa pri prejdení myšou na zvuk a na chvíľu
    aj po zmene hlasitosti klávesmi. Ovláda sa ťahaním, kolieskom aj šípkami.
  - **Zvuková stopa a titulky:** dve samostatné menu nad tlačidlom, ktoré ich otvorilo
    (jazyk, názov, kodek, kanály). Vybraná stopa je plná pilulka s fajkou; riadky sa pri
    výbere len aktualizujú, takže výber aj ripple sú animované. Menu titulkov má aj posun
    titulkov (spojená skupina −0,5 / −0,1 / zrušiť / +0,1 / +0,5 s); posun sa pri novom
    súbore vynuluje.
  - **Náhľad na posuvníku:** pri prechode myšou ukáže snímku z daného času (zaoblená karta
    nad časom).
  - **Zdroje:** karty s veľkým odznakom kvality (4K / 1080p / 720p), štítkami (DV, HDR10+,
    HEVC, Atmos, 7.1…), veľkosťou a skráteným popisom addonu; filtrovacie čipy podľa
    kvality s počtami.
  - **Epizódy:** série sú filtračné čipy, náhľad epizódy s číslom, pásik priebehu a
    značka videnej epizódy; vybraná epizóda má zaoblenejší náhľad a tlačidlo prehrať.
  - **Čipy:** rady čipov (série, kvalita zdrojov) nikdy nepretečú: posúvajú sa a pri okraji
    majú šípku. Čipy kvality sa ukážu, len keď sú zdroje.
  - **Prechody a načítavanie:** prechod na detail s pružinovým pohybom a morfujúci
    `LoadingIndicator` pri čakaní bez obsahu.
- **Polia:** vyplnené tonálne polia bez obrysu s ikonou (odkaz, kľúč), malým popisom nad
  textom a tlačidlom na vymazanie; pri fokuse sa zaoblia do pilulky.
- **Kde je pokojné:** nastavenia a snackbar. Zostávajú pri
  štandardnom M3 a krátkych prechodoch, ako odporúča Expressive „intensity budget“.
- **Pohyb:** pružinové krivky z M3 Expressive motion scheme (`spatial-*` pre polohu, veľkosť
  a tvar, `effects-*` pre farbu a priehľadnosť). Ak sú vo Windows vypnuté animačné efekty,
  všetky prechody sú okamžité a indikátor načítavania sa iba pomaly otáča.
- **Klávesnica:** Tab prechádza ovládacie prvky (fokus sa ukáže len pri klávesnici), šípky
  posúvajú v radoch a záložkách sérií, Enter/medzerník aktivuje, PageUp/PageDown posúva stránku.
- **Farby:** svetlá aj tmavá paleta sa počítajú z jednej farby (seed) Material farebným
  systémom (HCT tónové palety, spec M3 Expressive, crate `material-colors`). V Nastaveniach
  → Vzhľad sa volí téma (tmavá, svetlá, podľa systému) skupinou tlačidiel M3 Expressive
  (výber sa zmení na pilulku, fajka narastie, stlačené tlačidlo sa rozšíri) a farba
  (predvoľby, vlastná `#RRGGBB` alebo farba zvýraznenia Windows). „Podľa systému“ číta tému
  aplikácií Windows a zmenu témy či farby vo Windows prevezme do 2 s bez reštartu.
- **Jazyk:** rozbaľovacie menu s možnosťami Predvolený (podľa systému), English a
  Slovenčina; zmena platí okamžite. Predvolený jazyk sa riadi jazykom Windows
  (slovenčina/čeština → slovenčina, inak angličtina). Slovenčina je zdrojový jazyk; preklad
  je v `translations/en/LC_MESSAGES/absolute-cinema.po` a používa ho UI (`@tr`, preklady
  vložené do aplikácie) aj Rust (`src/i18n.rs`).
- **Písmo a ikony:** Google Sans Flex (variabilné, SIL OFL 1.1, `ui/fonts/`) je vložené
  do aplikácie. Ikony sú Material Symbols Rounded (Apache-2.0, `ui/icons-src/`), z ktorých
  `tools/gen_icons.py` generuje `ui/icons.slint`; vybrané položky navigácie majú vyplnenú
  variantu.
- **Odchýlky od špecifikácie:** Komponenty
  sú vlastné, nie z Material štýlu Slintu, ktorý má pevnú paletu. Pružiny sú aproximované
  kubickými krivkami, lebo Slint nemá fyzikálne animácie.

## História pozerania

Pozícia sa ukladá počas prehrávania (`history.json` vedľa `settings.json`). Pri ďalšom
spustení toho istého videa pokračuje, kde skončilo. Od 90 % sa video označí ako videné a pri
seriáli sa do „Pokračovať“ dostane ďalšia epizóda.

- **Import z Nuvio:** číta lokálne súbory Nuvio Desktop (`%APPDATA%\Nuvio`,
  `nuvio_watch_progress.properties` a `nuvio_watched.properties`).
- **Import zo Stremia:** prihlási sa do účtu cez verejné API Stremia, načíta knižnicu
  (rozpozerané a videné) a odhlási sa. Heslo sa nikam neukladá.
- Import nič neprepíše: novšie miestne údaje majú prednosť.

## Premenné prostredia

| Premenná | Význam |
|---|---|
| `ACINEMA_LIBMPV` | Cesta k `libmpv-2.dll` (inak sa hľadá vedľa `AbsoluteCinema.exe`) |
| `ACINEMA_HUD` | Zapne výkonový HUD hneď po štarte |
| `ACINEMA_MEMLOG` | Vypisuje text HUD-u (FPS, pamäť, pás náhľadov) do konzoly (meranie) |
| `ACINEMA_SKIP_LOG` | Vypisuje úseky z IntroDB, priebeh a výber streamu ďalšej epizódy (test) |
| `ACINEMA_BACK_AT` | Po zadaných sekundách odíde z prehrávača ako tlačidlo späť (test) |
| `ACINEMA_SMOKE` | Automatický test: posúva domovskú obrazovku, otvorí titul, prehrá ukážku, pretáča, loguje výkon a záseky, skončí |
| `ACINEMA_START` | `details`, `series`, `search`, `settings` alebo `scrolled`: po štarte otvorí danú obrazovku; `continue` otvorí prvú položku „Pokračovať“, `menu` jej menu, `lang-menu` menu jazyka, `import-nuvio` spustí import; `play:<url>` rovno prehrá adresu (pre vývoj) |
| `ACINEMA_THEME` | `light` alebo `dark`: vynúti tému bez uloženia (pre vývoj) |
| `ACINEMA_SIZE` | `ŠxV`, napr. `1600x880`: logická veľkosť okna (pre vývoj) |
| `ACINEMA_LANG` | `sk` alebo `en`: jazyk pre tento beh bez uloženia (pre vývoj) |
| `ACINEMA_OPEN_TRACKS` | po načítaní stôp otvorí menu titulkov; `audio` otvorí menu zvukových stôp (pre vývoj) |
| `ACINEMA_PLUGIN_LOG` | Vypisuje `console.log` pluginov a chyby ich JS úloh |
| `ACINEMA_VSYNC=dwm` | Časovanie snímok podľa kompozítora (`DwmFlush`) namiesto vsyncu ovládača |
| `ACINEMA_DATA_DIR` | Iný priečinok s nastaveniami (testy tak nemenia tvoj profil) |
| `ACINEMA_NO_ACTIVATE` | Okno sa otvorí mimo obrazovky a bez kradnutia klávesnice (automatické testy) |
| `ACINEMA_OPEN_TRACKS` | Po načítaní stôp otvorí menu titulkov (test) |
| `ACINEMA_SNAPSHOTS` + `ACINEMA_SNAPSHOT_AT` | Uloží obsah okna ako PNG do priečinka v zadaných sekundách, napr. `8,12`; funguje aj mimo obrazovky (test) |
| `ACINEMA_QUICK` | Po štarte otvorí hľadanie a zadá text (test) |
| `ACINEMA_PRESS_ALL` | Po zadaných sekundách ukáže všetky ripple efekty ako stlačené (test) |
| `ACINEMA_PEEK_VOLUME` | S `play:<url>`: po zadaných sekundách stíši o 5 %, čo ukáže panel hlasitosti (test) |
| `ACINEMA_PREVIEW_AT` | S `play:<url>`: vyžiada náhľady posuvníka pre zadané sekundy, napr. `30,200` (test) |
| `ACINEMA_PREVIEW_DUMP` | Priečinok, kam sa uložia náhľady posuvníka ako PNG (test) |
| `ACINEMA_MPV_OPTS` | Doplnkové voľby mpv `kľúč=hodnota,kľúč=hodnota` (vývoj) |

## Ovládanie prehrávača

Medzerník / K: pauza · ←/→: ±10 s · ↑/↓: hlasitosť · M: stlmiť · T: menu titulkov ·
Z / X: titulky skôr / neskôr o 0,1 s ·
C: ďalšie titulky (vypnuté → každá stopa → vypnuté) · A: ďalšia zvuková stopa · F alebo F11: celá obrazovka · Esc: ukončiť celú obrazovku /
späť · dvojklik: celá obrazovka · F3: HUD. Tlačidlo rýchlosti prepína 1× → 1,25× → 1,5× → 2× →
0,5× → 0,75×.

## Výkon (smoke test, Windows, viditeľné okno)

Prvá snímka ~0,75 s po štarte (s teplou cache). Posúvanie domovskej obrazovky bez zásekov
(najdlhšia snímka 5 – 11 ms), video zamknuté na frekvenciu displeja (62 FPS), render UI + videa
~1 ms na snímku. Pamäť (pracovná množina, HUD F3 ju rozpisuje): ~210 MB pri prehliadaní, ~410 MB počas
1080p a ~470 – 520 MB počas 4K videa. Dekódované obrázky v UI sú len 6 – 10 MB; väčšinu
pri videu tvorí reťazec dekódovania a vykresľovania (snímky skopírované z GPU, textúry
ovládača OpenGL), čo sa voľbami mpv (`fbo-format`, menej vlákien či rámcov dekódera,
rýchlejšie škálovanie) merateľne nezmenšilo. Vyrovnávacia pamäť streamu je v dočasnom
súbore na disku (`cache-on-disk`, súbor sa hneď zmaže), nie v RAM: 160 MB dopredu (~1 min
4K) a 40 MB dozadu, v RAM z nej ostáva pár MB. Hardvérové dekódovanie ostáva
`d3d11va-copy`: režimy bez kopírovania s OpenGL vykresľovaním nefungujú.

**Rýchlosť sťahovania:** mpv nemá vlastný limit, preto pri zapnutom limite (Nastavenia → Sieť)
ide HTTP prehrávača cez malý lokálny proxy (`src/throttle.rs`): HTTP sa preposiela, HTTPS ide
CONNECT tunelom (šifrovanie ostáva medzi prehrávačom a serverom). Spätný smer tempuje jeden
token bucket. „Šetriť linku“ sťahuje naplno, kým nie je v zásobe minúta videa, potom 1,5×
bitrate videa. `ACINEMA_NET_LOG=1` vypisuje spojenia cez proxy.

**Dolby Vision:** OpenGL vykresľovanie mpv v libmpv render API nevie použiť DV metadáta
(RPU). Profil 5 nemá HDR10 základ, takže bez nich je obraz zeleno-fialový. Keď má video
stopa DV profil (zo `track-list`), zapne sa filter libplacebo (`apply_dolbyvision`, na GPU
cez Vulkan), ktorý obraz prevedie na SDR BT.709; pri ďalšom súbore sa vypne. HUD (F3) ukazuje
profil a stav filtra. `ACINEMA_NO_DOVI=1` ho vypne, `ACINEMA_FORCE_DOVI=5` ho vynúti (test).

Preskakovanie a ďalšia epizóda (`src/skip.rs`, `src/upnext.rs`):

- **Úvod, zhrnutie, titulky:** počas úseku je vpravo dole tlačidlo „Preskočiť úvod /
  zhrnutie / titulky“ (pružne vyrastie, je tam aj pri skrytom ovládaní). Časy úsekov sú
  z kapitol súboru (pomenovaných „Intro“, „Opening“, „Recap“, „Previously on…“, „Credits“,
  „Ending“; pravidlá podľa NuvioDesktop) a z [IntroDB](https://introdb.app) podľa IMDb id,
  série a epizódy. Kapitoly majú pre každý druh prednosť; titulky sa zastavia pred scénou
  po titulkoch.
- **Ďalšia epizóda:** keď začnú titulky (bez ich času 30 s pred koncom), ukáže sa karta
  s obrázkom a názvom ďalšej epizódy, tlačidlom „Prehrať teraz“, ktorého výplň odpočítava
  10 s (počas pauzy stojí), a „Pozerať titulky“, ktoré kartu zavrie. Potom (alebo na konci
  videa) sa aktuálna epizóda označí ako videná a hľadá sa stream pre ďalšiu: zo všetkých
  addonov a pluginov, prednostne z rovnakého zdroja a v rovnakej kvalite (najviac 12 s).
  Keď sa nič nenájde, otvorí sa detail na tej epizóde.

Náhľad na posuvníku má dve vrstvy:

- **Pás náhľadov:** keď má hlavný stream aspoň 15 s vopred (alebo je načítaný do konca),
  druhá, tichá inštancia mpv na pozadí vytiahne snímky rovnomerne po celom videu, od hrubých
  po jemné (začiatok, polovica, štvrtiny…): jednu za minútu, 20 až 100, 192 × 108, spolu
  ~1 – 6 MB. Prejdenie myšou ukáže najbližšiu z nich okamžite. Pás sa ukladá na disk podľa
  videa, takže pri ďalšom pozeraní je hneď celý a druhá inštancia vôbec nevznikne.
- **Presná snímka:** tá istá inštancia skočí na kľúčovú snímku pod kurzorom (~0,5 – 1 s pri
  4K) a nahradí snímku z pásu. Neskoro prichádzajúca snímka pre starší kurzor nikdy
  neprepíše bližšiu.

Inštancia pridá ~130 MB, kým pracuje, a 10 s po poslednej práci sa zruší. Pás 10-minútového
4K videa (20 snímok) bol hotový za ~25 s.

## Známe obmedzenia

- Pár sekúnd po skoku vo videe sa objavilo ojedinelé zaseknutie (~150 ms); príčina ešte nie je známa.
- Testovacie HLS video v smoke teste sa občas po pár sekundách zasekne na strane siete
  (poškodené pakety); vtedy smoke test ukazuje ~10 FPS, hoci UI nič nebrzdí.
- Veľkosť písma nesleduje systémové zväčšenie textu a zmena systémovej témy počas behu sa
  prejaví až po reštarte (pri voľbe „Podľa systému“).
- Pri zapnutom vsyncu ovládača sa obrazovky bez videa počas animácie kreslia rýchlejšie, než je
  frekvencia displeja (ovládač ich nesynchronizuje); nespôsobuje to záseky, len zbytočnú prácu GPU.
- Pri prvom spustení videa môže byť jednorazový zásek (kompilácia shaderov mpv).
- `libmpv-2.dll` nie je súčasťou repozitára (má vyše 100 MB); je len v ZIP balíku releasu.
- HLS streamy, ktoré majú titulky v samostatných WebVTT stopách, ukazujú v menu len vložené
  skryté titulky (CEA-608); mpv cez FFmpeg tieto stopy neotvorí.
- Niektoré emoji v popisoch addonov (napr. 🏷) písmo ani systémová náhrada nevykreslí.

## Licencia

[GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

Súčasťou sú aj diela tretích strán pod vlastnými licenciami, kompatibilnými s GPL-3.0:
písmo Google Sans Flex (SIL Open Font License 1.1, [ui/fonts/OFL.txt](ui/fonts/OFL.txt)) a
ikony Material Symbols od Googlu (Apache-2.0, [ui/icons-src/LICENSE](ui/icons-src/LICENSE)) a
knižnica `material-colors` (MIT alebo Apache-2.0).

Projekt je inšpirovaný aplikáciou [Nuvio Desktop](https://github.com/NuvioMedia/NuvioDesktop)
(GPL-3.0). Kód prevzatý alebo preložený z nej je v hlavičke súboru označený zdrojom
(repozitár, cesta, commit) a autorstvom pôvodných autorov: týka sa to `src/plugins/polyfill.js`
a `src/plugins/call.js`; formát plugin repozitárov a správanie natívnych funkcií v
`src/plugins/` sa riadi Nuviom. AbsoluteCinema nepoužíva značku, logá, backend ani API kľúče Nuvia.
