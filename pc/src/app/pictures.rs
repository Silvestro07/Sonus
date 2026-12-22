//! Covers: decoded small and in the background, kept while they are likely to be shown again.
use super::{App, on_ui};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{cell::RefCell, collections::{HashMap, HashSet, VecDeque}, path::Path, sync::{Arc, Condvar, Mutex}};

const KEEP: usize = 400;
type Key = (String, u32);
#[derive(Default)]
struct Work { list: Mutex<VecDeque<Key>>, wake: Condvar }

pub struct Pictures { ready: RefCell<HashMap<Key, (Image, u64)>>, asked: RefCell<HashSet<Key>>, clock: RefCell<u64>, work: Arc<Work> }

pub fn decode(path: &str, size: u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let picture = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let picture = if picture.width() > size || picture.height() > size { picture.resize_to_fill(size, size, image::imageops::FilterType::Triangle) } else { picture };
    let picture = picture.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height()))
}

impl Pictures {
    pub fn new() -> Self {
        let work = Arc::new(Work::default());
        for _ in 0..2 {
            let work = work.clone();
            std::thread::spawn(move || loop {
                let key = {
                    let mut list = work.list.lock().unwrap_or_else(|error| error.into_inner());
                    // The newest request first: it is what the user is looking at now
                    loop { if let Some(key) = list.pop_back() { break key; } list = work.wake.wait(list).unwrap_or_else(|error| error.into_inner()); }
                };
                let buffer = decode(&key.0, key.1);
                on_ui(move |app| app.pictures.arrived(app, key, buffer));
            });
        }
        Self { ready: RefCell::default(), asked: RefCell::default(), clock: RefCell::new(0), work }
    }
    fn arrived(&self, app: &App, key: Key, buffer: Option<SharedPixelBuffer<Rgba8Pixel>>) {
        self.asked.borrow_mut().remove(&key);
        let mut ready = self.ready.borrow_mut();
        if ready.len() >= KEEP {
            let mut ages: Vec<u64> = ready.values().map(|entry| entry.1).collect();
            ages.sort_unstable();
            let limit = ages[KEEP / 4];
            ready.retain(|_, entry| entry.1 > limit);
        }
        ready.insert(key.clone(), (buffer.map(Image::from_rgba8).unwrap_or_default(), *self.clock.borrow()));
        drop(ready);
        app.picture_ready(&key.0);
    }
    /// The picture, or an empty one while it is being decoded (`picture_ready` tells when it is there).
    pub fn get(&self, path: Option<&str>, size: u32) -> Image {
        let Some(path) = path.filter(|path| !path.is_empty()) else { return Image::default() };
        let key = (path.to_owned(), size);
        *self.clock.borrow_mut() += 1;
        if let Some(entry) = self.ready.borrow_mut().get_mut(&key) { entry.1 = *self.clock.borrow(); return entry.0.clone(); }
        if self.asked.borrow_mut().insert(key.clone()) {
            if !Path::new(path).is_file() { self.asked.borrow_mut().remove(&key); return Image::default(); }
            self.work.list.lock().unwrap_or_else(|error| error.into_inner()).push_back(key);
            self.work.wake.notify_one();
        }
        Image::default()
    }
    pub fn clear(&self) { self.ready.borrow_mut().clear(); }
}
