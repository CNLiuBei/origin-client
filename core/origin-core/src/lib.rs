//! Origin 各平台共用的核心逻辑。
//!
//! 这里只放和界面、系统框架无关的规则：各家媒体服务器的接口、地址怎么改写、登录头该发给谁、
//! 本机存了哪些服务器、设备之间怎么同步、局域网配对和同步的整套流程、线路怎么选、有哪些设置、交给哪个播放器。
//! 界面、播放器、钥匙串和网络传输留在各平台用原生语言实现，通过 UniFFI 生成的绑定调用这里；
//! 核心需要平台提供的东西都在 `platform` 和各模块的接口里。

uniffi::setup_scaffolding!();

pub mod account;
pub mod address;
pub mod client;
pub mod cloud;
pub mod dates;
pub mod downloads;
pub mod endpoint;
pub mod http;
pub mod jellyfin;
mod json;
pub mod lan;
pub mod language;
pub mod models;
pub mod pairing;
pub mod platform;
pub mod playback;
pub mod plex;
pub mod request_auth;
pub mod route;
pub mod settings;
pub mod store;
pub mod sync;
pub mod tmdb;
mod url;
