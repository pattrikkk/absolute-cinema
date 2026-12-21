# Third-party components in the Windows package

## libmpv-2.dll (mpv)

The release zip ships `libmpv-2.dll`, the player library of
[mpv](https://mpv.io), built by
[shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake)
(build 20261210, git afd386480c, x86_64).

mpv as a whole is licensed under the GNU General Public License, version 2 or
later (GPLv2+); its parts and the libraries it is built with (FFmpeg,
libplacebo and others) are under GPL, LGPL and permissive licenses. This build
includes GPL components, so the DLL is distributed under the GPL; it is used
here under GPL version 3, the license of AbsoluteCinema (see `LICENSE`).

Source code:

- mpv: https://github.com/mpv-player/mpv (commit afd386480c)
- build scripts and the exact versions of every bundled library:
  https://github.com/shinchiro/mpv-winbuild-cmake (release 20261210)
- mpv's copyright and license details:
  https://github.com/mpv-player/mpv/blob/master/Copyright

The DLL is unmodified.

## Material Symbols, Google Sans Flex

Icons: Material Symbols (Apache-2.0, Google), `ui/icons-src/LICENSE`.
Font: Google Sans Flex (SIL Open Font License 1.1), `ui/fonts/OFL.txt`.
