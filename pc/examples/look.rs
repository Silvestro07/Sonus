//! Opens the interface with invented data and saves a picture: look <page> <out.png> [width height]
slint::include_modules!();
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
fn picture(seed: u32) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(120, 120);
    let (r, g, b) = ((seed * 83 % 200 + 40) as f32, (seed * 47 % 160 + 30) as f32, (seed * 131 % 200 + 50) as f32);
    for (index, pixel) in buffer.make_mut_slice().iter_mut().enumerate() { let light = 1.0 - (index / 120) as f32 / 170.0 - (index % 120) as f32 / 500.0; *pixel = Rgba8Pixel { r: (r * light) as u8, g: (g * light) as u8, b: (b * light) as u8, a: 255 }; }
    Image::from_rgba8(buffer)
}
fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> { ModelRc::new(VecModel::from(items)) }
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let window = MainWindow::new().unwrap();
    let size = |index: usize, other: u32| arguments.get(index).and_then(|text| text.parse().ok()).unwrap_or(other);
    window.window().set_size(slint::LogicalSize::new(size(3, 1400) as f32, size(4, 860) as f32));
    let titles = ["Luna di vetro", "Correnti", "Midnight Glass", "Sale", "Una canzone dal titolo davvero molto molto lungo che non ci sta", "Orbita", "Fiume", "Neon"];
    let artists = ["Aurora Test", "The Samples", "Marea", "Lina Prova"];
    let song = |index: usize| SongItem { id: index as i32, title: titles[index % 8].into(), artist: artists[index % 4].into(), album: "Album di prova".into(), length: "3:24".into(), minutes: format!("{} min", 240 / (index + 1)).into(), picture: picture(index as u32 + 1), favorite: index % 3 == 0, current: index == 2, selected: index == 4, online: true, badge: Default::default() };
    window.global::<Songs>().set_items(model((0..40).map(song).collect()));
    let songs = window.global::<Songs>();
    songs.set_kind("library".into()); songs.set_title("Libreria".into()); songs.set_detail("40 canzoni · 2 h 16 min · ascoltata 12 h".into()); songs.set_count(40); songs.set_movable(true); songs.set_sort("title".into());
    let nav = window.global::<Nav>();
    nav.set_page(arguments[1].as_str().into()); nav.set_downloads(2);
    nav.set_playlists(model((0..9).map(|index| PlaylistItem { id: index, name: ["Allenamento", "Notte", "Viaggio in macchina", "Con gli amici"][index as usize % 4].into(), detail: "24 canzoni".into(), picture: if index % 3 == 1 { Image::default() } else { picture(index as u32 + 20) }, shared: index == 3, smart: index == 1 }).collect()));
    let player = window.global::<Player>();
    player.set_has_song(true); player.set_title(titles[2].into()); player.set_artist(artists[2].into()); player.set_picture(picture(3)); player.set_position(0.38); player.set_time("1:18".into()); player.set_length("3:24".into()); player.set_volume(0.7); player.set_playing(true); player.set_favorite(true); player.set_shuffle(true);
    player.on_time_at(|_| "1:18".into());
    let home = window.global::<Home>();
    home.set_greeting("Buonasera, Silvestro".into()); home.set_total("12 h 40 min".into()); home.set_total_detail("184 canzoni · 32 artisti".into());
    home.set_days(model(["LUN", "MAR", "MER", "GIO", "VEN", "SAB", "DOM"].iter().enumerate().map(|(index, label)| DayItem { label: (*label).into(), value: "1 h 20 min".into(), share: [0.4, 0.62, 0.3, 0.85, 1.0, 0.0, 0.0][index], today: index == 4 }).collect()));
    let rank = |index: usize, names: &[&str]| RankItem { id: index as i32, title: names[index % names.len()].into(), subtitle: "".into(), value: format!("{} min", 240 / (index + 1)).into(), share: 1.0 / (index + 1) as f32, picture: picture(index as u32 + 7), estimated: false };
    home.set_songs(model((0..5).map(|index| rank(index, &titles)).collect())); home.set_artists(model((0..4).map(|index| rank(index, &artists)).collect()));
    home.set_recent(model((0..9).map(|index| TileItem { id: index as i32, title: titles[index % 8].into(), subtitle: artists[index % 4].into(), picture: picture(index as u32 + 30) }).collect()));
    let (weak, out) = (window.as_weak(), arguments[2].clone());
    slint::Timer::single_shot(std::time::Duration::from_millis(700), move || {
        let shot = weak.unwrap().window().take_snapshot().unwrap();
        image::save_buffer(&out, shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
        slint::quit_event_loop().unwrap();
    });
    window.run().unwrap();
}
