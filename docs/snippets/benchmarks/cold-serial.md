Measured 2026-12-17 on AMD Ryzen 9 9950X3D 16-Core Processor (32 CPUs, 63 GiB, Ubuntu 24.04.4 LTS, Linux 6.18.58.1-microsoft-standard-WSL2), with zox 0.1.0, tox 4.69.1 with tox-uv-bare 1.39.3, nox 2026.10.20 with nox-uv 0.8.2, and uv 0.13.17.

| Tool | Median | Range | Runs |
| --- | ---: | ---: | ---: |
| zox | 17.0 s | 16.7–17.1 s | 3 |
| tox | 18.0 s | 17.7–20.0 s | 3 |
| nox | 18.0 s | 17.6–21.1 s | 3 |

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
    title "Cold, serial (median)"
    x-axis [zox, tox, nox]
    y-axis "Seconds" 0 --> 20
    bar [17.0, 18.0, 18.0]
```

Rerun it with `uv run benchmarks/dataeval.py run --only cold-serial`.
