//! Generate examples/cxxehdemo.exe — the stage-13 acceptance image: a PE32+
//! that throws a C++ object of type `Derived` (Base subobject at offset 8) via
//! _CxxThrowException and catches it by `Base&` through a real
//! __CxxFrameHandler3 FuncInfo table (.pdata/.xdata). Proves ThrowInfo /
//! CatchableTypeArray parsing, base-class matching with PMD displacement, and
//! by-reference catch-object placement. Build: mrustc tools/gen_cxxeh.rs … then
//! run `simorgh run examples/cxxehdemo.exe --echo`.

fn main() {
    let (raw, caught) = simorgh::selftest::cxxeh_fixture();
    let path = "examples/cxxehdemo.exe";
    std::fs::write(path, &raw).expect("write exe");
    println!("wrote {} ({} bytes)", path, raw.len());
    println!("caught-object marker VA: {:#x}", caught);
}
