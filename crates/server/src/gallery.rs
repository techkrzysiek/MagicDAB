//! Slides of the services of the multiplex seen during this session (the
//! Slides view): the categorised slideshow (CatSLS, ETSI TS 101 499: category
//! and slide ids, category titles, click-through links), and for stations
//! without categories the last slides shown. The main receiver keeps those of
//! the multiplexes it left too (`Galleries`, in memory only): a scan or a
//! listener tuning away does not empty them.

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Slides of all the multiplexes the main receiver keeps, the one it is on
/// included: past it the multiplex left the longest ago loses its oldest.
const ALL: usize = 500;

/// Slide ids, one count for every gallery: a page that has a slide of one
/// multiplex never takes another's of the same id for it.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Last slides kept per service without categories, slides per service in all,
/// and slides of all services together.
const RECENT: usize = 30;
const PER_SERVICE: usize = 64;
const TOTAL: usize = 400;

struct Slide {
    id: u64,
    cat: Option<u8>,
    slide: Option<u8>,
    header: Value,
    data: Arc<Vec<u8>>,
}

#[derive(Default)]
pub struct Gallery {
    slides: HashMap<u32, VecDeque<Slide>>,
}

impl Gallery {
    fn len(&self) -> usize {
        self.slides.values().map(|l| l.len()).sum()
    }

    /// The oldest slide of all its services goes; false when none was left.
    fn drop_oldest(&mut self) -> bool {
        let Some(sid) = self.slides.iter().filter(|(_, l)| !l.is_empty()).min_by_key(|(_, l)| l[0].id).map(|(&k, _)| k) else {
            return false;
        };
        if let Some(l) = self.slides.get_mut(&sid) {
            l.pop_front();
        }
        true
    }

    /// Another multiplex: its slides start anew.
    pub fn clear(&mut self) {
        self.slides.clear();
    }

    /// Keep a slide shown by `sid`; `catslide` is its category and slide id
    /// (MOT parameter 0x25) when the station categorises its slides.
    pub fn add(&mut self, sid: u32, catslide: Option<(u8, u8)>, header: &Value, data: &Arc<Vec<u8>>) {
        let list = self.slides.entry(sid).or_default();
        match catslide {
            // a new version of the slide
            Some((c, s)) => list.retain(|x| !(x.cat == Some(c) && x.slide == Some(s))),
            // the same picture again
            None => list.retain(|x| !(x.cat.is_none() && *x.data == **data)),
        }
        list.push_back(Slide {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            cat: catslide.map(|c| c.0),
            slide: catslide.map(|c| c.1),
            header: header.clone(),
            data: data.clone(),
        });
        while list.iter().filter(|x| x.cat.is_none()).count() > RECENT {
            if let Some(i) = list.iter().position(|x| x.cat.is_none()) {
                list.remove(i);
            }
        }
        while list.len() > PER_SERVICE {
            list.pop_front();
        }
        // all services together: the oldest slides go
        while self.len() > TOTAL {
            if !self.drop_oldest() {
                break;
            }
        }
    }

    /// A slide taken out of its category (CategoryID 0 with its SlideID).
    pub fn decategorise(&mut self, sid: u32, slide: u8) {
        if let Some(list) = self.slides.get_mut(&sid) {
            list.retain(|x| x.cat.is_none() || x.slide != Some(slide));
        }
    }

    pub fn index_json(&self, sid: u32) -> Value {
        let slides: Vec<Value> = self
            .slides
            .get(&sid)
            .map(|l| {
                l.iter()
                    .map(|x| {
                        json!({
                            "id": x.id,
                            "category": x.cat,
                            "slide": x.slide,
                            "categoryTitle": x.header["categoryTitle"],
                            "clickThroughUrl": x.header["clickThroughUrl"],
                            "contentName": x.header["contentName"],
                            "mime": x.header["mime"],
                            "size": x.data.len(),
                            "seconds": x.header["seconds"],
                            "received": x.header["received"],
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"type": "gallery", "sid": sid, "slides": slides})
    }

    /// Pictures of `sid` the client does not have yet: (header, data).
    pub fn images(&self, sid: u32, have: &[u64]) -> Vec<(Value, Arc<Vec<u8>>)> {
        self.slides
            .get(&sid)
            .map(|l| {
                l.iter()
                    .filter(|x| !have.contains(&x.id))
                    .map(|x| (json!({"kind": "gallery", "sid": sid, "id": x.id, "mime": x.header["mime"]}), x.data.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The main receiver's galleries: the one of the channel it is on, and those
/// of the channels it left (with when), together at most `ALL` slides.
#[derive(Default)]
pub struct Galleries {
    channel: Option<String>,
    current: Gallery,
    left: Vec<(String, Gallery, Instant)>,
}

impl Galleries {
    /// The receiver tuned to `channel`: the gallery it had there comes back,
    /// the one it leaves is kept.
    pub fn tune(&mut self, channel: &str) {
        if self.channel.as_deref() == Some(channel) {
            return;
        }
        let back = self.left.iter().position(|(c, _, _)| c == channel).map(|i| self.left.remove(i).1).unwrap_or_default();
        let old = std::mem::replace(&mut self.current, back);
        if let Some(c) = self.channel.replace(channel.to_string()) {
            if old.len() > 0 {
                self.left.push((c, old, Instant::now()));
            }
        }
        self.trim();
    }

    pub fn add(&mut self, sid: u32, catslide: Option<(u8, u8)>, header: &Value, data: &Arc<Vec<u8>>) {
        self.current.add(sid, catslide, header, data);
        self.trim();
    }

    /// Past `ALL` slides the multiplex left the longest ago loses its oldest.
    fn trim(&mut self) {
        while self.current.len() + self.left.iter().map(|(_, g, _)| g.len()).sum::<usize>() > ALL {
            let Some(i) = self.left.iter().enumerate().min_by_key(|(_, (_, _, at))| *at).map(|(i, _)| i) else { break };
            if !self.left[i].1.drop_oldest() || self.left[i].1.len() == 0 {
                self.left.remove(i);
            }
        }
    }
}

impl std::ops::Deref for Galleries {
    type Target = Gallery;
    fn deref(&self) -> &Gallery {
        &self.current
    }
}

impl std::ops::DerefMut for Galleries {
    fn deref_mut(&mut self) -> &mut Gallery {
        &mut self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tune away and back keeps the slides; past 500 in all, the multiplex
    /// left the longest ago loses its oldest first.
    #[test]
    fn slides_of_a_multiplex_left_come_back() {
        let mut g = Galleries::default();
        let h = json!({"mime": "image/png"});
        g.tune("5A");
        g.add(1, None, &h, &pic(1));
        g.add(1, None, &h, &pic(2));
        g.tune("8B");
        assert_eq!(g.index_json(1)["slides"].as_array().unwrap().len(), 0);
        g.tune("5A");
        let back = g.index_json(1)["slides"].as_array().unwrap().len();
        assert_eq!(back, 2);
        g.tune("12C");
        for n in 0..250u32 {
            g.add(n, None, &h, &Arc::new(n.to_le_bytes().to_vec()));
        }
        g.tune("12D");
        for n in 0..252u32 {
            g.add(n, None, &h, &Arc::new((n + 1000).to_le_bytes().to_vec()));
        }
        let left: usize = g.left.iter().map(|(_, x, _)| x.len()).sum();
        assert_eq!(left + g.current.len(), ALL);
        // 5A was left first: it went first
        assert!(!g.left.iter().any(|(c, _, _)| c == "5A"));
        assert_eq!(g.current.len(), 252);
    }

    fn pic(n: u8) -> Arc<Vec<u8>> {
        Arc::new(vec![n; 10])
    }

    #[test]
    fn categories_keep_the_newest_version() {
        let mut g = Gallery::default();
        let h = json!({"mime": "image/jpeg"});
        g.add(1, Some((1, 1)), &h, &pic(1));
        g.add(1, Some((1, 2)), &h, &pic(2));
        g.add(1, Some((1, 1)), &h, &pic(3));
        let idx = g.index_json(1);
        assert_eq!(idx["slides"].as_array().unwrap().len(), 2);
        assert_eq!(idx["slides"][0]["size"], 10);
        assert_eq!(g.images(1, &[]).len(), 2);
        // pictures already shown are not sent again
        let have: Vec<u64> = idx["slides"].as_array().unwrap().iter().map(|s| s["id"].as_u64().unwrap()).collect();
        assert!(g.images(1, &have).is_empty());
    }

    #[test]
    fn recent_slides_without_repetitions() {
        let mut g = Gallery::default();
        let h = json!({});
        for i in 0..40u8 {
            g.add(2, None, &h, &pic(i % 35));
        }
        assert_eq!(g.index_json(2)["slides"].as_array().unwrap().len(), RECENT);
    }
}
