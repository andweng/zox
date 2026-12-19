Measured 2026-12-17 on AMD Ryzen 9 9950X3D 16-Core Processor (32 CPUs, 63 GiB, Ubuntu 24.04.4 LTS, Linux 6.18.58.1-microsoft-standard-WSL2), with zox 0.1.0, tox 4.69.1 with tox-uv-bare 1.39.3, nox 2026.10.20 with nox-uv 0.8.2, and uv 0.13.17.

| Tool | Serial median | Range | Parallel median | Range |
| --- | ---: | ---: | ---: | ---: |
| zox | 17.0 s | 16.7–17.1 s | 3.2 s | 3.0–3.7 s |
| tox | 18.0 s | 17.7–20.0 s | 3.2 s | 3.0–3.3 s |
| nox | 18.0 s | 17.6–21.1 s | 3.1 s | 3.0–3.1 s |

<div class="bench-chart"><svg viewBox="0 0 480 224" role="img" aria-label="Cold runs: median seconds">
<text x="0" y="12">Median seconds</text>
<line class="base" x1="36" x2="480" y1="196.0" y2="196.0"/>
<text x="30" y="200.0" text-anchor="end">0</text>
<line class="grid" x1="36" x2="480" y1="154.5" y2="154.5"/>
<text x="30" y="158.5" text-anchor="end">5</text>
<line class="grid" x1="36" x2="480" y1="113.0" y2="113.0"/>
<text x="30" y="117.0" text-anchor="end">10</text>
<line class="grid" x1="36" x2="480" y1="71.5" y2="71.5"/>
<text x="30" y="75.5" text-anchor="end">15</text>
<line class="grid" x1="36" x2="480" y1="30.0" y2="30.0"/>
<text x="30" y="34.0" text-anchor="end">20</text>
<rect x="324" y="3" width="10" height="10" rx="2" style="fill: var(--tool-1)"/>
<text x="339" y="12">zox</text>
<rect x="376" y="3" width="10" height="10" rx="2" style="fill: var(--tool-2)"/>
<text x="391" y="12">tox</text>
<rect x="428" y="3" width="10" height="10" rx="2" style="fill: var(--tool-3)"/>
<text x="443" y="12">nox</text>
<text x="147.0" y="214" text-anchor="middle">Serial</text>
<path d="M109.0,196 V58.9 a4.0,4.0 0 0 1 4.0,-4.0 H129.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-1)"><title>zox, serial: 17.0 s</title></path>
<path d="M135.0,196 V50.3 a4.0,4.0 0 0 1 4.0,-4.0 H155.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-2)"><title>tox, serial: 18.0 s</title></path>
<path d="M161.0,196 V50.9 a4.0,4.0 0 0 1 4.0,-4.0 H181.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-3)"><title>nox, serial: 18.0 s</title></path>
<text x="369.0" y="214" text-anchor="middle">Parallel</text>
<path d="M331.0,196 V173.5 a4.0,4.0 0 0 1 4.0,-4.0 H351.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-1)"><title>zox, parallel: 3.2 s</title></path>
<path d="M357.0,196 V173.3 a4.0,4.0 0 0 1 4.0,-4.0 H377.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-2)"><title>tox, parallel: 3.2 s</title></path>
<path d="M383.0,196 V174.3 a4.0,4.0 0 0 1 4.0,-4.0 H403.0 a4.0,4.0 0 0 1 4.0,4.0 V196 Z" style="fill: var(--tool-3)"><title>nox, parallel: 3.1 s</title></path>
</svg></div>

Rerun it with `uv run benchmarks/dataeval.py run --only cold-serial cold-parallel`.
