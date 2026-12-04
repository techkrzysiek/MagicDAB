//! One complete pass of a MOT directory carousel (SPI, a slideshow in
//! directory mode) as it came: the packets of its packet address from a MOT
//! directory on, until all the objects of the directory came and the next
//! directory starts, and the objects of that pass.

use crate::mot::{MotDecoder, MotObject};
use std::time::Instant;

/// Most bytes of packets one pass may take: a bigger carousel is not kept.
pub const MAX_PASS_BYTES: usize = 16 << 20;

pub struct CarouselPass {
    pub address: u16,
    /// The packets back to back as they came (headers and CRCs).
    pub packets: Vec<u8>,
    pub packet_count: usize,
    /// The objects of the pass, each once, in the order they were first complete.
    pub objects: Vec<MotObject>,
    /// How long the pass took (s).
    pub seconds: f32,
}

/// Collects the packets of one address into passes of its carousel.
#[derive(Default)]
pub struct CarouselCapture {
    packets: Vec<u8>,
    count: usize,
    /// A decoder of this pass only: when it has every object, the pass is complete.
    mot: MotDecoder,
    objects: Vec<MotObject>,
    started: Option<Instant>,
    /// Transport id of the directory the pass is of.
    directory: Option<u16>,
    complete: bool,
}

impl CarouselCapture {
    /// A data packet of the address (with a good CRC), before the data group
    /// it may complete goes to `data_group`. Returns the pass it completed:
    /// the packets from a directory to this one, the first packet of the
    /// next directory, once all the objects came.
    pub fn packet(&mut self, address: u16, pkt: &[u8]) -> Option<CarouselPass> {
        let first = (pkt[0] >> 2) & 0b10 != 0;
        // (the data group type is the low nibble of the data group header's first byte)
        let directory = first && pkt.len() > 3 && pkt[3] & 0x0F == 6;
        let mut pass = None;
        if directory {
            if let (true, Some(t0)) = (self.complete, self.started) {
                pass = Some(CarouselPass {
                    address,
                    packets: std::mem::take(&mut self.packets),
                    packet_count: self.count,
                    objects: std::mem::take(&mut self.objects),
                    seconds: t0.elapsed().as_secs_f32(),
                });
            }
            // (a directory repeated within the pass does not end it before all the objects came)
            if pass.is_some() || self.started.is_none() {
                *self = CarouselCapture { started: Some(Instant::now()), ..Default::default() };
            }
        }
        if self.started.is_some() {
            if self.packets.len() + pkt.len() > MAX_PASS_BYTES {
                *self = CarouselCapture::default();
                return pass;
            }
            self.packets.extend_from_slice(pkt);
            self.count += 1;
        }
        pass
    }

    /// A data group of the address, after its last packet went to `packet`.
    pub fn data_group(&mut self, dg: &[u8]) {
        if self.started.is_none() {
            return;
        }
        let mut out = Vec::new();
        self.mot.process(dg, &mut out);
        match (self.directory, self.mot.directory.as_ref().map(|d| d.0)) {
            (None, Some(t)) => self.directory = Some(t),
            // a new version of the carousel within the pass: from its directory again
            (Some(a), Some(b)) if a != b => {
                *self = CarouselCapture::default();
                return;
            }
            _ => {}
        }
        for o in out {
            // (an object the carousel repeats within the pass: once, as it came last)
            match self.objects.iter_mut().find(|x| x.transport_id == o.transport_id) {
                Some(x) => *x = o,
                None => self.objects.push(o),
            }
        }
        if self.mot.carousel_progress().is_some_and(|p| p.objects > 0 && p.objects_done >= p.objects) {
            self.complete = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::crc16_ccitt;
    use crate::packet::{PacketDecoder, PacketEvent};

    /// MSC data group: type, transport id, segment `seg` (last or not), the
    /// segmentation header and `payload`, with a CRC.
    fn group(dg_type: u8, tid: u16, seg: u16, last: bool, payload: &[u8]) -> Vec<u8> {
        // extension 0, CRC 1, segment 1, user access 1, type; continuity 0, repetition 0
        let mut g = vec![0b0111_0000 | dg_type, 0];
        g.extend_from_slice(&(((last as u16) << 15) | seg).to_be_bytes());
        // user access: transport id flag, length 2, transport id
        g.push(0b0001_0010);
        g.extend_from_slice(&tid.to_be_bytes());
        g.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        g.extend_from_slice(payload);
        let crc = crc16_ccitt(&g);
        g.extend_from_slice(&crc.to_be_bytes());
        g
    }

    /// The data group in 24-byte packets of address 5.
    fn packets(dg: &[u8], ci: &mut u8) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = dg.chunks(19).collect();
        chunks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let fl = match (i == 0, i == chunks.len() - 1) {
                    (true, true) => 0b11,
                    (true, false) => 0b10,
                    (false, true) => 0b01,
                    _ => 0b00,
                };
                let mut p = vec![(*ci << 4) | (fl << 2), 5, c.len() as u8];
                *ci = (*ci + 1) & 3;
                p.extend_from_slice(c);
                p.resize(22, 0);
                let crc = crc16_ccitt(&p);
                p.extend_from_slice(&crc.to_be_bytes());
                p
            })
            .collect()
    }

    /// MOT header core and ContentName of an SPI object (content type 7).
    fn header(body_size: usize, name: &str) -> Vec<u8> {
        let mut params = vec![0xCC, (name.len() + 1) as u8, 0x00];
        params.extend_from_slice(name.as_bytes());
        let hs = 7 + params.len();
        let mut h = vec![
            (body_size >> 20) as u8,
            (body_size >> 12) as u8,
            (body_size >> 4) as u8,
            ((body_size as u8 & 0x0F) << 4) | (hs >> 9) as u8,
            (hs >> 1) as u8,
            ((hs as u8 & 1) << 7) | (7 << 1),
            0x00,
        ];
        h.extend_from_slice(&params);
        h
    }

    /// A MOT directory of one object: transport id 2, `size` bytes, "a.xml".
    fn directory(size: usize) -> Vec<u8> {
        let mut entries = 2u16.to_be_bytes().to_vec();
        entries.extend_from_slice(&header(size, "a.xml"));
        let total = 13 + entries.len();
        let mut d = (total as u32).to_be_bytes().to_vec();
        // one object, no period, no segment size, no directory extension
        d.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0]);
        d.extend_from_slice(&entries);
        d
    }

    #[test]
    fn a_pass_is_the_packets_from_a_directory_to_the_next_once_all_objects_came() {
        let body: Vec<u8> = (0..60u8).collect();
        let mut ci = 0;
        let mut loop_packets = Vec::new();
        loop_packets.extend(packets(&group(6, 1, 0, true, &directory(body.len())), &mut ci));
        loop_packets.extend(packets(&group(4, 2, 0, true, &body), &mut ci));
        // (repeated within the loop, as carousels do with small objects)
        loop_packets.extend(packets(&group(4, 2, 0, true, &body), &mut ci));
        let mut dec = PacketDecoder::new();
        let mut cap = CarouselCapture::default();
        let mut passes = Vec::new();
        // a part of a pass first (no directory yet), then three loops
        let all: Vec<Vec<u8>> = loop_packets[2..].iter().chain(loop_packets.iter().cycle().take(loop_packets.len() * 3)).cloned().collect();
        let frame: Vec<u8> = all.concat();
        dec.push_events(&frame, |e| match e {
            PacketEvent::Packet(a, p) => passes.extend(cap.packet(a, p)),
            PacketEvent::Group(_, g) => cap.data_group(&g),
        });
        // loops 1 and 2 complete (the third waits for the next directory)
        assert_eq!(passes.len(), 2);
        let want: Vec<u8> = loop_packets.concat();
        for p in &passes {
            assert_eq!(p.packets, want);
            assert_eq!(p.packet_count, loop_packets.len());
            assert_eq!(p.objects.len(), 1);
            assert_eq!(p.objects[0].content_name, "a.xml");
            assert_eq!(p.objects[0].body, body);
        }
    }
}
