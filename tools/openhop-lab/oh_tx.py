import logging, time
logging.basicConfig(level=logging.WARNING)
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
print("mode after begin:", hex(l.getMode()))
data = list(b"hello rustrepeater")
l.beginPacket()
l._payloadTxRx = len(data)
l.writeBuffer(0, tuple(data), len(data))
print("endPacket:", l.endPacket(timeout=2000))
t0 = time.time()
while time.time() - t0 < 3.0:
    irq = l.getIrqStatus()
    if irq & 0x8:
        print("TxDone! after %.2fs" % (time.time() - t0))
        break
    time.sleep(0.002)
else:
    print("no TxDone after 3s, irq=%04X mode=%02X err=%04X"
          % (l.getIrqStatus(), l.getMode(), l.getErrorStatus() if hasattr(l,'getErrorStatus') else l.getStatusErrors() if hasattr(l,'getStatusErrors') else -1))
