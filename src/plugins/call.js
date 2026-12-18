// SPDX-License-Identifier: GPL-3.0-only
//
// Ported from Nuvio Desktop (https://github.com/NuvioMedia/NuvioDesktop), file
// composeApp/src/fullCommonMain/kotlin/com/nuvio/app/features/plugins/runtime/js/JsBindings.kt
// at commit 9419c682c8287af87ab245f067fd972ee87067ad.
// Copyright (C) Nuvio Media and contributors, licensed under GPL-3.0.
// Extracted verbatim from the Kotlin string templates; behaviour is unchanged
// so that existing Nuvio plugins run as-is.


            (async function() {
                try {
                    var getStreams = module.exports.getStreams || globalThis.getStreams;
                    if (!getStreams) {
                        console.error("getStreams function not found on module.exports or globalThis");
                        __capture_result(JSON.stringify([]));
                        return;
                    }
                    var args = JSON.parse(__get_call_args());
                    var season = args.season == null ? undefined : args.season;
                    var episode = args.episode == null ? undefined : args.episode;
                    var result = await getStreams(args.tmdbId, args.mediaType, season, episode);
                    __capture_result(JSON.stringify(result || []));
                } catch (e) {
                    console.error("getStreams error:", e && e.message ? e.message : e, e && e.stack ? e.stack : "");
                    __capture_result(JSON.stringify([]));
                }
            })();
        