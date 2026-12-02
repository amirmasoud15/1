//! Generate examples/wasapidemo.exe — the stage-11 acceptance image: a PE32
//! guest that renders a 440 Hz tone through the modern Windows audio stack
//! (WASAPI): CoCreateInstance(MMDeviceEnumerator) -> GetDefaultAudioEndpoint ->
//! Activate(IAudioClient) -> Initialize -> GetService(IAudioRenderClient) ->
//! Start -> GetBuffer/ReleaseBuffer -> Stop, then prints "WASAPI OK".
//! Run: simorgh run examples/wasapidemo.exe --echo
//! Audio proof: SIMORGH_AUDIO_DUMP=examples/wasapidemo.wav simorgh run ...

fn main() {
    let raw = simorgh::selftest::wasapi_fixture();
    let path = "examples/wasapidemo.exe";
    std::fs::write(path, &raw).expect("write exe");
    println!("wrote {} ({} bytes)", path, raw.len());
}
