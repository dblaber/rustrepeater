import logging, sys, time
logging.basicConfig(level=logging.WARNING)
from openhop_core.hardware.transports.ch341_spi_transport import CH341SPITransport
from openhop_core.hardware.lora.LoRaRF.SX126x import SX126x

tr = CH341SPITransport(bus=3, address=8)
gm = tr._gpio_manager
ch = tr._ch341
sx = SX126x()
sx.set_gpio_manager(gm)
sx.set_spi_transport(tr)
sx.setSpi(0, 0)
sx.setManualCsPin(0)      # MeshToad: CS = ch341 gpio0
sx.setPins(reset=2, busy=4, irq=-1, txen=-1, rxen=-1)

ok = sx.reset()
print("reset:", ok)
sx.setStandby(sx.STANDBY_RC)
print("mode after standby (want STDBY_RC=%d):" % sx.STATUS_MODE_STDBY_RC, sx.getMode())
# register round trip on a scratchable register
sx.writeRegister(0x08D7, (0x42,), 1)
time.sleep(0.005)
r = sx.readRegister(0x08D7, 1)
print("PA_RAMP readback:", [hex(x) for x in r], "want 0x42")
