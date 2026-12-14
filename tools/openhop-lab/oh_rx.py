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
print("mode after begin:", hex(l.getMode()))
l.request(l.RX_CONTINUOUS)
print("mode after request:", hex(l.getMode()))
t0 = time.time(); n = 0; last = t0
while time.time() - t0 < 40:
    irq = l.getIrqStatus()
    if irq & (l.IRQ_RX_DONE | l.IRQ_CRC_ERR | l.IRQ_TIMEOUT | l.IRQ_HEADER_ERR):
        mode = hex(l.getMode())
        rssi = snr = None
        try: rssi, snr, _ = l.getPacketStatus()
        except Exception: pass
        pl, ptr = (0, 0)
        try: pl, ptr = l.getRxBufferStatus()
        except Exception: pass
        data = bytes(l.readBuffer(ptr, pl)) if pl > 0 else b""
        print("irq=%04X mode=%s len=%d rssi=%s snr=%s data=%s" %
              (irq, mode, pl, rssi, snr, data.hex()[:80]))
        n += 1
        l.clearIrqStatus(l.IRQ_RX_DONE | l.IRQ_CRC_ERR | l.IRQ_TIMEOUT | l.IRQ_HEADER_ERR)
        if irq & (l.IRQ_TIMEOUT | l.IRQ_CRC_ERR | l.IRQ_HEADER_ERR):
            l.request(l.RX_CONTINUOUS)
    if time.time() - last > 10:
        last = time.time()
        print("t=%.0fs events=%d mode=%s" % (last - t0, n, hex(l.getMode())))
    time.sleep(0.003)
print("done events=", n)
