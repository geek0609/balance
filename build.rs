fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/balance.manifest");
    // Embed an application manifest in MSVC builds so the process sees the real
    // Windows version. Unmanifested executables are told they run on Windows 8,
    // which makes version checks (including the updater's) fail on Windows 10/11.
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows && msvc {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("packaging/windows/balance.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // An object without contents, in place of OpenSSL. See .cargo/config.toml.
        let library =
            std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("libcrypto.lib");
        let machine: u16 = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("aarch64") => 0xAA64,
            Ok("x86") => 0x014C,
            _ => 0x8664,
        };
        let mut empty = [0; 20];
        empty[..2].copy_from_slice(&machine.to_le_bytes());
        std::fs::write(&library, empty).expect("write the empty library");
        println!(
            "cargo:rustc-link-search=native={}",
            library.parent().unwrap().display()
        );
        println!("cargo:rerun-if-changed=assets/balance.ico");
        let icon = std::fs::read("assets/balance.ico").expect("assets/balance.ico");
        let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
        std::fs::write(&out, icon_resource(&icon)).expect("write the icon resource");
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

/// An icon file as a compiled Windows resource, so that no resource compiler
/// is needed. A resource file is a list of headers, each followed by its data.
fn icon_resource(ico: &[u8]) -> Vec<u8> {
    const ICON: u16 = 3;
    const ICON_GROUP: u16 = 14;
    let mut res = Vec::new();
    let mut add = |kind: u16, id: u16, data: &[u8]| {
        res.extend((data.len() as u32).to_le_bytes());
        res.extend(32_u32.to_le_bytes());
        for value in [0xFFFF, kind, 0xFFFF, id, 0, 0] {
            res.extend(value.to_le_bytes());
        }
        // Moveable and pure, US English.
        for value in [0x1030_u16, 0x0409, 0, 0, 0, 0] {
            res.extend(value.to_le_bytes());
        }
        res.extend(data);
        res.resize(res.len().next_multiple_of(4), 0);
    };
    let number = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    add(0, 0, &[]);
    for index in 0..count {
        let entry = 6 + 16 * usize::from(index);
        let (size, start) = (number(entry + 8), number(entry + 12));
        add(ICON, index + 1, &ico[start..start + size]);
        group.extend(&ico[entry..entry + 12]);
        group.extend((index + 1).to_le_bytes());
    }
    add(ICON_GROUP, 1, &group);
    res
}
