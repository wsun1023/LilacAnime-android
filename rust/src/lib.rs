//! LilacAnime's Android backend in Rust, loaded by RustNative.kt as liblilac_rust.so.
//!
//! The page (src/index.html in the app's nodejs-project assets) is served from http://127.0.0.1:38917 by this library
//! (server.rs): its files, the stored copy of its localStorage, the event stream it listens to, the stream proxy its
//! player reads through (stream.rs) and its IPC calls (`window.lilac.*`, POST /__lilac_ipc/<channel>, answered in ipc/).
//!
//! Each `Java_com_lilac_anime_android_RustNative_<name>` here is `external fun <name>` in RustNative.kt.

// `!(x > y)` on floats is deliberate throughout (ported from the JS): NaN counts as "not greater", which `x <= y`
// would not say. The others are about shape (big error types, long argument lists, nested tuples), left as they are.
#![allow(
    clippy::neg_cmp_op_on_partial_ord,
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

pub mod bridge;
pub mod cast_gateway;
pub mod dpi_proxy;
pub mod ech;
pub mod ext;
pub mod files;
pub mod ipc;
pub mod read;
pub mod secret;
pub mod server;
pub mod stream;

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;

fn to_jstring(env: &JNIEnv, text: &str) -> jstring {
    match env.new_string(text) {
        Ok(value) => value.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg(target_os = "android")]
fn init_logging() {
    // Debug lines are this crate's own (not reqwest's and the like), and they pass only once server::start turns them on
    // (Config::debug_log, set by debug builds); until then the ceiling is Info, as before.
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("LilacRust")
            .with_max_level(log::LevelFilter::Debug)
            .with_filter(
                android_logger::FilterBuilder::new()
                    .filter_level(log::LevelFilter::Info)
                    .filter_module("lilac_rust", log::LevelFilter::Debug)
                    .build(),
            ),
    );
    log::set_max_level(log::LevelFilter::Info);
}
#[cfg(not(target_os = "android"))]
fn init_logging() {}

/// The library's version and target, to check that it is in the APK and loads.
#[no_mangle]
pub extern "system" fn Java_com_lilac_anime_android_RustNative_nativeVersion(env: JNIEnv, _class: JClass) -> jstring {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text = format!("lilac_rust {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);
        to_jstring(&env, &text)
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Starts the app server (once; a second call gives the first one's answer). `config` is server::Config as JSON. Gives
/// back `{"port":…}` or `{"error":"…"}`.
#[no_mangle]
pub extern "system" fn Java_com_lilac_anime_android_RustNative_nativeStartServer(
    mut env: JNIEnv,
    _class: JClass,
    config: JString,
) -> jstring {
    init_logging();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let config: String = match env.get_string(&config) {
            Ok(value) => value.into(),
            Err(error) => return to_jstring(&env, &serde_json::json!({ "error": error.to_string() }).to_string()),
        };
        let answer = match serde_json::from_str::<server::Config>(&config) {
            Ok(config) => match server::start(config) {
                Ok(started) => serde_json::json!({ "port": started.port }),
                Err(error) => serde_json::json!({ "error": error }),
            },
            Err(error) => serde_json::json!({ "error": format!("bad config: {error}") }),
        };
        to_jstring(&env, &answer.to_string())
    }));
    match result {
        Ok(value) => value,
        Err(_) => {
            log::error!("[panic] nativeStartServer panicked");
            std::ptr::null_mut()
        }
    }
}
