//! Fills an empty data folder with an invented library: demo <folder> <media folder>
use sonus::{config::{Paths, Settings}, db::{Database, NewSong}};
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let paths = Paths { data: arguments[1].as_str().into() };
    assert!(!paths.database().exists(), "folder already used");
    paths.create().unwrap();
    let mut db = Database::open(&paths).unwrap();
    let titles = ["Luna di vetro", "Correnti", "Midnight Glass", "Sale", "Una canzone dal titolo davvero molto molto lungo che non ci sta da nessuna parte", "Orbita", "Fiume", "Neon"];
    let artists = ["Aurora Test", "The Samples", "Marea", "Lina Prova", "Quinto Piano"];
    let mut ids = Vec::new();
    for index in 0..60usize {
        let cover = paths.covers().join(format!("demo{}.png", index % 14));
        if index < 14 {
            let seed = index as f32;
            image::RgbImage::from_fn(300, 300, |x, y| {
                let (x, y) = (x as f32 / 300.0, y as f32 / 300.0);
                let wave = ((x * (3.0 + seed % 4.0) + seed).sin() * (y * (2.0 + seed % 3.0) - seed).cos() + 1.0) / 2.0;
                let circle = if ((x - 0.5).powi(2) + (y - 0.45).powi(2)).sqrt() < 0.22 { 0.35 } else { 0.0 };
                let tone = |shift: f32| (((seed * 1.7 + shift + wave * 1.6).sin() * 0.5 + 0.5) * 0.75 + circle).min(1.0) * 230.0;
                image::Rgb([tone(0.0) as u8, tone(2.1) as u8, tone(4.2) as u8])
            }).save(&cover).unwrap();
        }
        let file = paths.music().join(format!("demo{index}.mp3"));
        if index < 6 { std::fs::copy(std::path::Path::new(&arguments[2]).join("tone.mp3"), &file).unwrap(); }
        let path = if index < 6 { file.to_string_lossy().into_owned() } else { format!("stream:https://www.youtube.com/watch?v=demo{index:07}") };
        let id = db.add_song(&NewSong { path: &path, title: &format!("{}{}", titles[index % 8], if index >= 8 { format!(" {}", index / 8 + 1) } else { String::new() }), artist: artists[index % 5], album: ["Notturno", "Onde", "Prova generale"][index % 3], duration: if index < 6 { 0.0 } else { 150.0 + index as f64 * 3.0 }, cover: (index % 9 != 8).then(|| cover.to_str().unwrap()), source: "stream", url: path.strip_prefix("stream:"), hidden: false }).unwrap();
        if index % 4 == 0 { db.set_favorite(id, true).unwrap(); }
        ids.push(id);
    }
    for (turn, id) in ids.iter().enumerate().flat_map(|(index, id)| std::iter::repeat_n((index, *id), 1 + 60 / (index + 2))) { let listen = db.start_listen(id).unwrap(); db.add_listened(listen, 60_000 + turn as i64 * 3000).unwrap(); }
    db.spread_for_tests();
    for (index, name) in ["Allenamento", "Notte", "Viaggio in macchina", "Con gli amici"].iter().enumerate() { let id = db.create_playlist(name, if index == 1 { "Per dormire" } else { "" }, None).unwrap(); db.add_to_playlist(id, &ids[index * 7..index * 7 + 12]).unwrap(); }
    let mut settings = Settings::load(&paths.settings());
    settings.set("volume", 0); settings.set("profileName", "Demo");
    settings.set("lastQueue", ids[..20].to_vec()); settings.set("lastSongId", ids[2]); settings.set("lastPosition", 2000);
    settings.save().unwrap();
}
