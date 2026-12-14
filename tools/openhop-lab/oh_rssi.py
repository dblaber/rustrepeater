import logging, time
logging.basicConfig(level=logging.ERROR)
from openhop_core.hardware.transports.ch341_spi_transport import CH341SPITransport
from openhop_core.hardware.sx1262_wrapper import SX1262Radio
tr = CH341SPITransport(bus=3, address=8)
gm = tr._gpio_manager
r = SX1262Radio(
    cs_pin=0, reset_pin=2, busy_pin=4, irq_pin=6, rxen_pin=1, txen_pin=-1,
    frequency=906875000, tx_power=22, spreading_factor=11, bandwidth=250000,
    coding_rate=5, preamble_length=16, sync_word=0x3444,
    use_dio2_rf=True, use_dio3_tcxo=True, dio3_tcxo_voltage=1.8,
    spi_transport=tr, gpio_manager=gm,
)
print("begin:", r.begin())
l = r.lora
l.request(l.RX_CONTINUOUS)
vals = []
t0 = time.time(); last = 0
while time.time() - t0 < 30:
    try:
        v = l.getRssiInst()
    except Exception as e:
        print("getRssiInst failed:", e); break
    vals.append(v)
    time.sleep(0.01)
    if time.time() - last > 5:
        last = time.time()
        m = max(vals[-500:]) if vals else None
        print("t=%.0fs recent_max=%s n=%d" % (last - t0, m, len(vals)))
vals.sort()
print("min=%s p50=%s p95=%s max=%s n=%d" % (vals[0], vals[len(vals)//2], vals[int(len(vals)*0.95)], vals[-1], len(vals)))
