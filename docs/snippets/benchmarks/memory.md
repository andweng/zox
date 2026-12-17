Measured 2026-12-17 on AMD Ryzen 9 9950X3D 16-Core Processor (32 CPUs, 63 GiB, Ubuntu 24.04.4 LTS, Linux 6.18.58.1-microsoft-standard-WSL2), with zox 0.1.0, tox 4.69.1 with tox-uv-bare 1.39.3, nox 2026.10.20 with nox-uv 0.8.2, and uv 0.13.17.

| Tool | Median time | Range | Median peak memory | Range | Runs |
| --- | ---: | ---: | ---: | ---: | ---: |
| zox | 180.9 s | 173.9–187.8 s | 4.7 GiB | 4.5–4.7 GiB | 3 |
| zox, no thread settings | 180.4 s | 173.0–180.9 s | 4.7 GiB | 4.7–4.8 GiB | 3 |
| tox | 168.5 s | 168.4–219.8 s | 8.9 GiB | 8.9–9.0 GiB | 3 |
| nox | 174.8 s | 163.9–175.7 s | 8.9 GiB | 8.9–9.0 GiB | 3 |

```mermaid
---
config:
  xyChart:
    height: 300
  themeVariables:
    xyChart:
      backgroundColor: "transparent"
      plotColorPalette: "#2e70ac"
      titleColor: "#8a8f98"
      xAxisLabelColor: "#8a8f98"
      xAxisTitleColor: "#8a8f98"
      xAxisLineColor: "#8a8f98"
      xAxisTickColor: "#8a8f98"
      yAxisLabelColor: "#8a8f98"
      yAxisTitleColor: "#8a8f98"
      yAxisLineColor: "#8a8f98"
      yAxisTickColor: "#8a8f98"
---
xychart-beta
    title "Peak memory on 8 CPUs (median)"
    x-axis [zox, tox, nox]
    y-axis "GiB" 0 --> 9
    bar [4.7, 8.9, 8.9]
```

Rerun it with `uv run benchmarks/dataeval.py run --only memory`.
