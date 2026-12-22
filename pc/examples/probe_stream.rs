//! Asks for the light version of a song in different ways: probe_stream <helper folder> <deno> <link>
use sonus::{db::now, net, youtube::{HelperPaths, YouTube}};
use std::{path::PathBuf, time::Duration};
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(&arguments[1]);
    let links = tempfile::tempdir().unwrap();
    let youtube = YouTube::new(HelperPaths { python: root.join("py/python.exe"), script: concat!(env!("CARGO_MANIFEST_DIR"), "/helper/sonus_youtube.py").into(),
        engine: root.join("wheels"), deno: arguments[2].clone().into(), cache: root.join("bench/cache-helper") }, links.path().join("links.json"));
    for round in 0..4 {
        let found = youtube.resolve(&arguments[3], round > 0, false).unwrap();
        let Some(link) = found.quick_link() else { println!("no light version"); continue };
        let size = link.url.split("clen=").nth(1).and_then(|text| text.split('&').next()).unwrap_or("?").to_owned();
        println!("round {round}: size {size}, wait for the good one {:.1}s, headers {:?}", found.available_at - now(), link.headers.iter().map(|header| header.0.as_str()).collect::<Vec<_>>());
        let ask = |name: &str, headers: &[(String, String)], range: &str| {
            let mut request = net::agent().get(&link.url).header("Range", range);
            for (name, value) in headers { request = request.header(name, value); }
            match request.header("Accept-Encoding", "identity").call() { Ok(answer) => println!("  {name}: {}", answer.status().as_u16()), Err(error) => println!("  {name}: {error}") }
        };
        let mut sorted = link.headers.clone();
        sorted.sort();
        ask("as the app does, 10 MB range", &link.headers, "bytes=0-10485759");
        ask("sorted headers, 10 MB range ", &sorted, "bytes=0-10485759");
        sorted.reverse();
        ask("reversed,       10 MB range ", &sorted, "bytes=0-10485759");
        ask("as the app does, 64 KB range", &link.headers, "bytes=0-65535");
        std::thread::sleep(Duration::from_millis(1500));
        ask("again after 1.5 s           ", &link.headers, "bytes=0-10485759");
    }
}
