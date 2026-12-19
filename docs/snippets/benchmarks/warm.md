Measured 2026-12-17 on AMD Ryzen 9 9950X3D 16-Core Processor (32 CPUs, 63 GiB, Ubuntu 24.04.4 LTS, Linux 6.18.58.1-microsoft-standard-WSL2), with zox 0.1.0, tox 4.69.1 with tox-uv-bare 1.39.3, nox 2026.10.20 with nox-uv 0.8.2, and uv 0.13.17.

| Tool | Serial median | Range | Parallel median | Range |
| --- | ---: | ---: | ---: | ---: |
| zox | 1.4 s | 1.4–1.4 s | 0.8 s | 0.8–0.9 s |
| tox | 2.2 s | 2.2–2.2 s | 1.7 s | 1.7–1.8 s |
| nox | 2.1 s | 2.0–2.1 s | 1.1 s | 1.1–1.1 s |

<div class="bench-chart"><svg viewBox="0 0 480 224" role="img" aria-label="Warm runs: median seconds">
<text x="0" y="12">Median seconds</text>
<line class="base" x1="36" x2="480" y1="196.0" y2="196.0"/>
<text x="30" y="200.0" text-anchor="end">0</text>
<line class="grid" x1="36" x2="480" y1="162.8" y2="162.8"/>
<text x="30" y="166.8" text-anchor="end">0.5</text>
<line class="grid" x1="36" x2="480" y1="129.6" y2="129.6"/>
<text x="30" y="133.6" text-anchor="end">1</text>
<line class="grid" x1="36" x2="480" y1="96.4" y2="96.4"/>
<text x="30" y="100.4" text-anchor="end">1.5</text>
<line class="grid" x1="36" x2="480" y1="63.2" y2="63.2"/>
<text x="30" y="67.2" text-anchor="end">2</text>
<line class="grid" x1="36" x2="480" y1="30.0" y2="30.0"/>
<text x="30" y="34.0" text-anchor="end">2.5</text>
<rect x="324" y="3" width="10" height="10" rx="2" style="fill: var(--tool-1)"/>
<text x="339" y="12">zox</text>
<rect x="376" y="3" width="10" height="10" rx="2" style="fill: var(--tool-2)"/>
<text x="391" y="12">tox</text>
<rect x="428" y="3" width="10" height="10" rx="2" style="fill: var(--tool-3)"/>
<text x="443" y="12">nox</text>
<text x="147.0" y="214" text-anchor="middle">Serial</text>
<path d="M109.0,196 V105.7 a4.0,4.0 0 0 1 4.0,-4.0 H129.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-1)"><title>zox, serial: 1.4 s</title></path>
<path d="M135.0,196 V54.6 a4.0,4.0 0 0 1 4.0,-4.0 H155.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-2)"><title>tox, serial: 2.2 s</title></path>
<path d="M161.0,196 V61.2 a4.0,4.0 0 0 1 4.0,-4.0 H181.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-3)"><title>nox, serial: 2.1 s</title></path>
<text x="369.0" y="214" text-anchor="middle">Parallel</text>
<path d="M331.0,196 V145.6 a4.0,4.0 0 0 1 4.0,-4.0 H351.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-1)"><title>zox, parallel: 0.8 s</title></path>
<path d="M357.0,196 V87.8 a4.0,4.0 0 0 1 4.0,-4.0 H377.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-2)"><title>tox, parallel: 1.7 s</title></path>
<path d="M383.0,196 V129.6 a4.0,4.0 0 0 1 4.0,-4.0 H403.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-3)"><title>nox, parallel: 1.1 s</title></path>
</svg></div>

Rerun it with `uv run benchmarks/dataeval.py run --only warm-serial warm-parallel`.
