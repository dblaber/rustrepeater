import logging, time
logging.basicConfig(level=logging.WARNING)
from openhop_core.hardware.ch341 import ch341_async as ca
from openhop_core.hardware.transports.ch341_spi_transport import CH341SPITransport
from openhop_core.hardware.sx1262_wrapper import SX1262Radio

# log every SPI payload the driver sends
core = ca.CH341Async._spi_transfer_impl_core
def logged(self, data_out, read_len=0):
    r = core(self, data_out, read_len)
    print("SPI out:", " ".join(f"{b:02X}" for b in data_out), "| in:", " ".join(f"{b:02X}" for b in r[:8]))
    return r
ca.CH341Async._spi_transfer_impl_core = logged

tr = CH341SPITransport(bus=3, address=8)
gm = tr._gpio_manager
r = SX1262Radio(
    cs_pin=0, reset_pin=2, busy_pin=4, irq_pin=6, rxen_pin=1, txen_pin=-1,
    frequency=906875000, tx_power=22, spreading_factor=11, bandwidth=250000,
    coding_rate=5, preamble_length=16, sync_word=0x3444,
    use_dio2_rf=True, use_dio3_tcxo=True, dio3_tcxo_voltage=1.8,
    spi_transport=tr, gpio_manager=gm,
)
from openhop_core.hardware.lora.LoRaRF.SX126x import SX126x
l = SX126x()
l.set_gpio_manager(gm)
l.set_spi_transport(tr)
l.setSpi(0, 0)
l.setManualCsPin(0)
l.setPins(reset=2, busy=4, irq=-1, txen=-1, rxen=-1)
print("== reset ==");        l.reset(); time.sleep(0.05)
print("mode:", l.getMode())
print("== standby ==");      l.setStandby(l.STANDBY_RC)
print("== packettype ==");   l.setPacketType(l.LORA_MODEM); time.sleep(0.01)
print("mode:", l.getMode())
print("== tcxo ==")
l.setDio3TcxoCtrl(l.DIO3_OUTPUT_1_8, l.TCXO_DELAY_10); time.sleep(0.05)
print("mode after tcxo:", l.getMode())
print("== regulator ==");    l.setRegulatorMode(l.REGULATOR_DC_DC)
print("== calib ==");        l.calibrate(0x7F); l.busyCheck()
print("mode:", l.getMode())
