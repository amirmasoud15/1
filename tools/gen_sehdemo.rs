//! Generate examples/sehdemo.exe — the stage-9 acceptance image: a modern
//! PE32+ that raises a structured exception inside a __try, catches it with a
//! table-based __except (.pdata/.xdata), then reads a string resource and an
//! RCDATA blob (.rsrc), proves its TLS callback + __declspec(thread) data, and
//! calls a delay-bound import. Build: mrustc tools/gen_sehdemo.rs … then run.

fn main() {
    let (raw, tlsval, cbreason, tick) = simorgh::selftest::seh_rsrc_fixture();
    let path = "examples/sehdemo.exe";
    std::fs::write(path, &raw).expect("write exe");
    println!("wrote {} ({} bytes)", path, raw.len());
    println!("marker VAs: tls={:#x} cb_reason={:#x} tick={:#x}", tlsval, cbreason, tick);
}
