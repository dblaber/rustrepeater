# openhop-lab — byte-level reference driver experiments

Python scripts driving the **same board through openhop's own MIT-licensed
`openhop-core` driver** (the byte-level ground truth we validated
`rustmesh-sx1262` against). Run them with the reference venv:

```sh
./scripts/get-references.sh                # one-time setup
references/ohvenv/bin/python tools/openhop-lab/oh_test2.py
```

| Script | Purpose |
|---|---|
| `oh_test.py` | register read/write sanity through openhop |
| `oh_test2.py` | `begin()` + mode check |
| `oh_err.py` | begin + device-error dump |
| `oh_trace.py` | monkey-patches openhop's SPI core, logs every tx/rx byte |
| `oh_tx.py` | begin + one TX + IRQ poll (compare with `rspike` byte-for-byte) |

Findings these produced are in PLAN.md §1.3 (e.g. openhop's calibration
commands never execute on a CH341-LSB-glitch host — which is why it
"works" there).

- `oh_rx.py` — 40 s continuous-RX dump (ground truth for rr-daemon monitor).
- `oh_rssi.py` — 30 s instantaneous-RSSI stats (antenna sanity probe; dBm = -value/2).
