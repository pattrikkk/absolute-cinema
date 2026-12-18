# SPDX-License-Identifier: GPL-3.0-only
# Usage: python tools/gen_loading_indicator.py out.slint, then paste the output over
# the LoadingIndicator component in ui/components.slint.
# Generates the LoadingIndicator component for components.slint.
N = 40
step = 360 / N
props = []
for k in range(N):
    a = f"{k * step:g}deg"
    props.append(
        f"    property <float> r{k}: root.rr * (1 + (1 - root.f) * root.a1 * cos(root.n1 * {a}) + root.f * root.a2 * cos(root.n2 * {a}));\n"
        f"    property <float> x{k}: root.c + root.r{k} * cos({a} + root.rot);\n"
        f"    property <float> y{k}: root.c + root.r{k} * sin({a} + root.rot);")
def mid(i, j):
    return f'((root.x{i} + root.x{j}) / 2) + " " + ((root.y{i} + root.y{j}) / 2)'
# Split into small string properties: one long concatenation overflows the
# Slint compiler's stack.
G = 5
parts = []
for g in range(N // G):
    segs = []
    for k in range(g * G, g * G + G):
        j = (k + 1) % N
        segs.append(f'" Q " + root.x{k} + " " + root.y{k} + " " + {mid(k, j)}')
    parts.append(f"    property <string> p{g}: " + "\n        + ".join(segs) + ";")
props.append("\n".join(parts))
props.append(f'    property <string> m0: "M " + {mid(N-1, 0)};')
commands = "root.m0 + " + " + ".join(f"root.p{g}" for g in range(N // G)) + ' + " Z"'

out = f'''// M3 Expressive loading indicator: a rotating shape that morphs through a
// set of rounded polygons (burst, cookies, pentagon, oval...). For short,
// unmeasurable waits. `contained` draws it on a primary-container circle.
// With reduced motion it keeps one shape and only turns slowly.
export component LoadingIndicator inherits Rectangle {{
    in property <length> size: 48px;
    in property <bool> contained;
    in property <color> tint: root.contained ? Theme.on-primary-container : Theme.primary;
    in property <color> container: Theme.primary-container;
    in property <string> label: "Načítava sa";
    width: size;
    height: size;
    border-radius: size / 2;
    background: root.contained ? root.container : transparent;
    accessible-role: progress-indicator;
    accessible-label: root.label;

    property <float> ms: animation-tick() / 1ms;
    property <int> idx: Motion.reduce ? 0 : mod(floor(root.ms / 650), 7);
    property <float> q: Motion.reduce ? 0 : min(1, (root.ms - floor(root.ms / 650) * 650) / 420);
    // Fast-out curve with a small overshoot, like the expressive spatial spring.
    property <float> f: 1 - (1 - root.q) * (1 - root.q) * (1 - root.q) * (1 - 2.2 * root.q);
    property <[float]> lobes: [10, 9, 5, 2, 8, 4, 6];
    property <[float]> depth: [0.10, 0.08, 0.09, 0.15, 0.07, 0.11, 0.08];
    property <float> n1: root.lobes[root.idx];
    property <float> a1: root.depth[root.idx];
    property <float> n2: root.lobes[mod(root.idx + 1, 7)];
    property <float> a2: root.depth[mod(root.idx + 1, 7)];
    property <angle> rot: root.ms * (Motion.reduce ? 0.06deg : 0.2deg) + root.idx * 40deg + root.f * 40deg;
    property <float> c: root.size / 2px;
    property <float> rr: root.size / 1px * (root.contained ? 0.30 : 0.38);
{chr(10).join(props)}
    Path {{
        width: root.size;
        height: root.size;
        viewbox-width: root.size / 1px;
        viewbox-height: root.size / 1px;
        fill: root.tint;
        stroke: transparent;
        commands: {commands};
    }}
}}
'''
open(__import__('sys').argv[1], 'w', encoding='utf-8').write(out)
