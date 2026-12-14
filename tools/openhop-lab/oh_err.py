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
print("mode:", hex(l.getMode()), "devErr:", hex(l.getDeviceErrors()))
time.sleep(0.3)
print("mode:", hex(l.getMode()), "err:", hex(l.getError()))
