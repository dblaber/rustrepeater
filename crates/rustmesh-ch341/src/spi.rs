//! SPI stream framing with the mandatory per-command CS toggle (§1.3-15)
//! and empirical 0xA8 stream semantics (§1.3-16).

use crate::device::{Ch341, CMD_SPI_STREAM};
use crate::error::{Error, Result};

fn rev_byte(b: u8) -> u8 {
    b.reverse_bits()
}

impl Ch341 {
    /// One SPI transaction bracketed by a CS (GPIO0) low→high toggle: the
    /// SX1262 latches commands on the CS rising edge, so every frame must be
    /// clocked with CS low and released after (§1.3-15). Clocks `out`, then
    /// `read_len` extra bytes while capturing MISO; returns the reversed MISO
    /// from the padding phase (or of `out` when `read_len == 0`).
    pub fn spi_frame(&self, out: &[u8], read_len: usize) -> Result<Vec<u8>> {
        self.uio_stream(Some(self.gpio_out & !1), Some(self.gpio_dir))?;
        let r = self.spi_frame_inner(out, read_len);
        self.uio_stream(Some(self.gpio_out | 1), Some(self.gpio_dir))?;
        r
    }

    fn spi_frame_inner(&self, out: &[u8], read_len: usize) -> Result<Vec<u8>> {
        // Empirical bridge semantics (probe --inlen, PLAN §1.3-16): a 0xA8
        // stream of L wire bytes yields exactly L-1 IN bytes of sampled MISO
        // (the header byte consumes one); UIO writes yield none. So clock
        // `out` + `read_len` filler bytes and read wire_len-1: the last
        // `read_len` bytes are the MISO response.
        let mut stream: Vec<u8> = out.iter().copied().map(rev_byte).collect();
        // The clone answers starting two clocks into the stream: IN =
        // [stale, status, data...]. meshtasticd's GetIRQ wire clocks
        // opcode + 3 dummies for a 4-byte IN ([a8 48 00 00 00], §1.3-16).
        // Fillers are 0x00 like meshtasticd: with 0xFF fillers this clone
        // never enables MISO in RX mode (reads echo prior MOSI bytes).
        if read_len > 0 {
            stream.resize(out.len() + read_len + 1, 0x00u8);
        }
        let mut miso: Vec<u8> = Vec::with_capacity(stream.len());
        let mut off = 0;
        while off < stream.len() {
            // The 0xA8 stream command carries at most 30 payload bytes per
            // EP2 packet (MAX_PAYLOAD-1 header byte).
            let now = (stream.len() - off).min(30);
            let mut packet = Vec::with_capacity(1 + now);
            packet.push(CMD_SPI_STREAM);
            packet.extend_from_slice(&stream[off..off + now]);
            self.write_all(&packet)?;
            let mut resp = vec![0u8; packet.len() - 1];
            self.read_exact(&mut resp)?;
            miso.extend(resp.into_iter().map(rev_byte));
            off += now;
        }
        if read_len > 0 {
            let off = out.len() + 1;
            if miso.len() < off + read_len {
                return Err(Error::ShortTransfer {
                    expected: read_len,
                    got: miso.len().saturating_sub(off),
                });
            }
            Ok(miso[off..off + read_len].to_vec())
        } else {
            Ok(miso)
        }
    }

    /// SPI write of `data` (single CS frame).
    pub fn spi_write(&self, data: &[u8]) -> Result<()> {
        self.spi_frame(data, 0).map(|_| ())
    }

    /// SPI read: clock `header` bytes, then capture `len` bytes (single CS
    /// frame). Returns the captured bytes.
    pub fn spi_read(&self, header: &[u8], len: usize) -> Result<Vec<u8>> {
        self.spi_frame(header, len)
    }
}
