//! Pictures the app has itself, those of the window the Companion follows. Studio names one in
//! `/read/views` instead of sending its pixels, and the detector looks at it before Studio asks:
//! while the app waits for the window to be still.

use crate::{Device, Engine, lock};
use lilyzono_pipeline::detections::{Detection, View};
use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread,
};

pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Picture({} x {})", self.width, self.height)
    }
}

struct Found {
    views: Vec<(View, Vec<Detection>)>,
    provider: &'static str,
}

struct Held {
    picture: Arc<Picture>,
    /// A newer picture has come.
    old: AtomicBool,
    /// Locked while the detector looks, so that a request waits for what is about to be there.
    found: Mutex<Option<Found>>,
}

#[derive(Default)]
pub(crate) struct Ahead {
    /// The newest picture, and its name once it has one.
    held: Mutex<Option<(Option<String>, Arc<Held>)>>,
    /// The views asked for last, and of which size of picture. The next page is read like it.
    habit: Mutex<Option<([usize; 2], Vec<View>)>>,
}

impl Engine {
    /// A picture that will probably be read. It is not kept beyond the next one.
    pub fn expect(self: &Arc<Self>, picture: Arc<Picture>) {
        self.take(None, picture);
    }

    /// The picture that Studio will ask about by this name.
    pub fn hold(self: &Arc<Self>, name: String, picture: Arc<Picture>) {
        self.take(Some(name), picture);
    }

    fn take(self: &Arc<Self>, name: Option<String>, picture: Arc<Picture>) {
        let mut newest = lock(&self.ahead.held);
        if let Some((known, held)) = newest.as_mut()
            && (Arc::ptr_eq(&held.picture, &picture)
                || [held.picture.width, held.picture.height] == [picture.width, picture.height]
                    && held.picture.rgba == picture.rgba)
        {
            *known = name.or(known.take());
            return;
        }
        let held = Arc::new(Held {
            picture,
            old: AtomicBool::new(false),
            found: Mutex::default(),
        });
        if let Some((_, before)) = newest.replace((name, Arc::clone(&held))) {
            before.old.store(true, SeqCst);
        }
        drop(newest);
        // A processor needs a second and more for it, and has other things to do.
        let card = self.reader.loaded().is_some_and(|name| name != "cpu");
        let size = [held.picture.width, held.picture.height];
        let habit = lock(&self.ahead.habit).clone();
        let habit = habit.filter(|(of, _)| card && *of == size);
        if let Some((_, views)) = habit {
            let engine = Arc::clone(self);
            thread::spawn(move || {
                // Whoever asks meets the same error and hears of it.
                let _ = engine.look(&held, &views, Device::Gpu);
            });
        }
    }

    fn look(
        &self,
        held: &Held,
        views: &[View],
        device: Device,
    ) -> Result<(Vec<Vec<Detection>>, &'static str), String> {
        let mut found = lock(&held.found);
        if let Some(found) = &*found {
            let known = views.iter().map(|view| {
                let of = found.views.iter().find(|(of, _)| of == view);
                of.map(|(_, detections)| detections.clone())
            });
            if let Some(known) = known.collect() {
                return Ok((known, found.provider));
            }
        }
        let Picture {
            width,
            height,
            rgba,
        } = &*held.picture;
        let (all, provider) =
            self.read_views_while(rgba, [*width, *height], views, device, &|| {
                !held.old.load(SeqCst)
            })?;
        *found = Some(Found {
            views: views.iter().copied().zip(all.iter().cloned()).collect(),
            provider,
        });
        Ok((all, provider))
    }

    /// Studio sends pixels: parts of pages while the reader scrolls. Looking at the whole of the
    /// next picture would only be in the way.
    pub(crate) fn read_others(&self) {
        *lock(&self.ahead.habit) = None;
    }

    /// Like [`Engine::read_views`] for a picture given to [`Engine::hold`].
    pub(crate) fn read_held(
        &self,
        name: &str,
        [width, height]: [usize; 2],
        views: &[View],
        device: Device,
    ) -> Result<(Vec<Vec<Detection>>, &'static str), String> {
        let newest = lock(&self.ahead.held);
        let held = newest
            .as_ref()
            .filter(|(known, held)| {
                known.as_deref() == Some(name)
                    && [held.picture.width, held.picture.height] == [width, height]
            })
            .map(|(_, held)| Arc::clone(held))
            .ok_or("The picture is no longer here")?;
        drop(newest);
        *lock(&self.ahead.habit) = Some(([width, height], views.to_vec()));
        self.look(&held, views, device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: View = View {
        left: 0.0,
        top: 0.0,
        width: 1.0,
        height: 1.0,
    };

    fn picture(grey: u8) -> Arc<Picture> {
        Arc::new(Picture {
            width: 1,
            height: 1,
            rgba: vec![grey; 4],
        })
    }

    /// As if the detector had looked at the newest picture.
    fn find(engine: &Engine) -> Arc<Held> {
        let (_, held) = lock(&engine.ahead.held).clone().unwrap();
        *lock(&held.found) = Some(Found {
            views: vec![(VIEW, Vec::new())],
            provider: "found before",
        });
        held
    }

    #[test]
    fn what_was_found_ahead_answers_for_the_same_picture_only() {
        let engine = Engine::new("none".into(), "none".into());
        let ask = |name| engine.read_held(name, [1, 1], &[VIEW], Device::Gpu);
        engine.expect(picture(1));
        let first = find(&engine);
        assert!(ask("1-1").is_err(), "it has no name yet");
        engine.hold("1-1".into(), picture(1));
        assert_eq!(ask("1-1").unwrap(), (vec![Vec::new()], "found before"));
        engine.expect(picture(1));
        assert!(ask("1-1").is_ok(), "seeing it again takes no name away");
        assert!(
            engine
                .read_held("1-1", [2, 1], &[VIEW], Device::Gpu)
                .is_err()
        );

        assert!(!first.old.load(SeqCst));
        engine.hold("1-2".into(), picture(2));
        assert!(first.old.load(SeqCst));
        assert!(ask("1-1").is_err());
        find(&engine);
        assert!(ask("1-2").is_ok());
    }

    #[test]
    fn the_next_picture_is_read_like_the_last_one_until_parts_are_read() {
        let engine = Engine::new("none".into(), "none".into());
        engine.hold("1-1".into(), picture(1));
        find(&engine);
        engine
            .read_held("1-1", [1, 1], &[VIEW], Device::Gpu)
            .unwrap();
        assert_eq!(*lock(&engine.ahead.habit), Some(([1, 1], vec![VIEW])));
        engine.read_others();
        assert_eq!(*lock(&engine.ahead.habit), None);
    }
}
