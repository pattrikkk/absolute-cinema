# Kino

Desktopový mediálny prehrávač zameraný na plynulosť: **Rust + [Slint](https://slint.dev) + [libmpv](https://mpv.io)**.
Katalóg sa načítava cez otvorený Stremio addon protokol, prehráva sa cez mpv a video aj UI sa
vykresľujú v jednej OpenGL scéne (bez webview, bez druhého okna).

> Stav: **prototyp**. Funguje prehliadanie katalógu, detail a prehrávanie. Knižnica,
> pokračovanie v pozeraní, synchronizácia (Trakt/Simkl) a titulky z addonov zatiaľ chýbajú.

## Architektúra

| Vrstva | Súbor | Poznámka |
|---|---|---|
| UI | `ui/app.slint` | Prehliadanie, detail, prehrávač, výkonový HUD (F3) |
| Katalóg | `src/catalog.rs` | Stremio addon protokol, predvolene Cinemeta |
| Obrázky | `src/images.rs` | Sťahovanie, cache na disku, dekódovanie a zmenšenie na pracovných vláknach (LIFO: najprv to, čo je na obrazovke) |
| mpv | `src/mpv.rs` | libmpv sa načítava za behu, udalosti na vlastnom vlákne |
| Video | `src/video.rs` | mpv render API kreslí do back buffera Slintu pod UI |
| Meranie | `src/perf.rs` | Rendering hook, časovanie snímok, HUD |

UI vlákno nikdy nedekóduje obrázky ani nečaká na sieť alebo mpv.

## Build

Potrebuješ Rust (stable, MSVC toolchain na Windows) a `libmpv-2.dll` (napr. z
[mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases), balík `mpv-dev`).

```powershell
copy .cargo\config.example.toml .cargo\config.toml   # a uprav cestu k libmpv-2.dll
cargo run --release
```

V zabalenej verzii stačí položiť `libmpv-2.dll` vedľa `kino.exe`.

## Premenné prostredia

| Premenná | Význam |
|---|---|
| `KINO_LIBMPV` | Cesta k `libmpv-2.dll` (inak sa hľadá vedľa `kino.exe`) |
| `KINO_ADDON` | Iný Stremio-kompatibilný katalógový addon (predvolene Cinemeta) |
| `KINO_HUD` | Zapne výkonový HUD hneď po štarte |
| `KINO_SMOKE` | Automatický test: scrolluje, prehrá ukážku, pretáča, loguje výkon a skončí |
| `KINO_VSYNC=driver` | Použije vsync GL ovládača namiesto časovania podľa kompozítora (DWM) |

## Ovládanie prehrávača

Medzerník / K: pauza · ←/→: ±10 s · ↑/↓: hlasitosť · F alebo F11: celá obrazovka ·
Esc: ukončiť celú obrazovku / späť · dvojklik: celá obrazovka · F3: HUD.

## Známe obmedzenia

- **Časovanie snímok na Windows nie je overené pri viditeľnom okne.** Merania doteraz bežali so
  zakrytým oknom, kde Windows prezentáciu škrtí. Predvolene sa používa časovanie podľa
  kompozítora (`DwmFlush`); `KINO_VSYNC=driver` prepne na vsync ovládača.
- Pri prvom spustení videa môže byť jednorazový zásek (kompilácia shaderov mpv); ďalšie
  spustenia používajú cache shaderov.
- `libmpv-2.dll` nie je súčasťou repozitára.

## Licencia

[GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

Projekt je inšpirovaný aplikáciou [Nuvio Desktop](https://github.com/NuvioMedia/NuvioDesktop)
(GPL-3.0). Kód, ktorý z nej prevezmeme alebo preložíme, bude v hlavičke súboru označený
zdrojom (repozitár, cesta, commit) a autorstvom pôvodných autorov. Kino nepoužíva značku,
logá, backend ani API kľúče Nuvia.
