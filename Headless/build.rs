// Links headless.cpp (C ABI) against the core's static libs: build those first with
// msbuild Mesen.sln -t:Core -t:Lua -t:SevenZip -t:Utilities -p:Configuration=Release -p:Platform=x64
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    cc::Build::new()
        .cpp(true)
        .file("headless.cpp")
        .include(&root)
        .include(root.join("Core"))
        .define("WIN32", None)
        .define("NDEBUG", None)
        .flag("/std:c++17")
        .flag("/EHsc")
        .static_crt(true)
        .compile("headless");
    println!("cargo:rustc-link-search=native={}", root.join("bin/win-x64/Release").display());
    for lib in ["Core", "Utilities", "Lua", "SevenZip", "winmm", "ole32", "oleaut32"] {
        println!("cargo:rustc-link-lib={lib}");
    }
    println!("cargo:rerun-if-changed=headless.cpp");
}
