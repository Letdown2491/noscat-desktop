//! Sharing the screen, and seeing another device's, is Linux only so far.

use noscat_client::screen::{ScreenHost, ScreenRequest};

pub const CAN_VIEW: bool = false;

pub struct Decoder;

impl Decoder {
    pub fn new() -> Option<Self> {
        None
    }

    pub fn decode(&mut self, _data: &[u8]) -> Result<Option<image::RgbaImage>, ()> {
        Err(())
    }
}

pub fn available() -> bool {
    false
}

pub fn takes_input() -> bool {
    false
}

pub fn choose() -> Result<Option<String>, String> {
    Err("Sharing the screen works only on Linux so far.".into())
}

pub struct Host;

impl Host {
    pub fn new(_token: Option<String>, _save: async_channel::Sender<Option<String>>) -> Self {
        Self
    }
}

impl ScreenHost for Host {
    fn takes_input(&self) -> bool {
        false
    }

    fn view(&self, _request: ScreenRequest) {}
}
