//! The app server on a PC, for testing: `cargo run --bin lilac-server -- <nodejs-project> <user data> [port]`.

fn main() {
    let mut args = std::env::args().skip(1);
    let root = args.next().expect("nodejs-project folder");
    let user_data = std::path::PathBuf::from(args.next().expect("user data folder"));
    let port: u16 = args.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let config = lilac_rust::server::Config {
        root: root.into(),
        downloads: user_data.join("Downloads"),
        temp: None,
        user_data,
        bridge: std::env::var("LILAC_ANDROID_BRIDGE").unwrap_or_default(),
        version: env!("CARGO_PKG_VERSION").into(),
        ports: Some(vec![port]),
        announce: false,
        token: std::env::var("LILAC_TOKEN").unwrap_or_default(),
        secret_key: std::env::var("LILAC_SECRET_KEY").unwrap_or_default(),
        debug_log: std::env::var_os("LILAC_DEBUG_LOG").is_some(),
    };
    let started = lilac_rust::server::start(config).expect("server");
    println!("LILAC_RUST_PORT={}", started.port);
    loop {
        std::thread::park();
    }
}
