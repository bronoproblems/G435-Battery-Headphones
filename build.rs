use std::{env, fs, path::PathBuf};

const ICON: &[u8] = include_bytes!("resources/app.ico");
const APP_NAME: &str = "G435 Battery";

fn main() {
    println!("cargo:rerun-if-changed=resources/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut resources = Vec::new();
    add_resource(&mut resources, 0, 0, 0, &[]);
    add_icons(&mut resources);
    add_resource(&mut resources, 16, 1, 0x0409, &version_info());

    let path = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"))
        .join("g435-battery.res");
    fs::write(&path, resources).expect("Write Windows resources");
    println!("cargo:rustc-link-arg-bin=g435-battery={}", path.display());
}

fn add_icons(resources: &mut Vec<u8>) {
    let count = u16::from_le_bytes([ICON[4], ICON[5]]);
    let mut group = ICON[..6].to_vec();
    for id in 1..=count {
        let entry_offset = 6 + (usize::from(id) - 1) * 16;
        let entry = &ICON[entry_offset..entry_offset + 16];
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        add_resource(resources, 3, id, 0x0409, &ICON[offset..offset + size]);
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    add_resource(resources, 14, 1, 0x0409, &group);
}

fn add_resource(file: &mut Vec<u8>, kind: u16, id: u16, language: u16, data: &[u8]) {
    for number in [data.len() as u32, 32] {
        file.extend_from_slice(&number.to_le_bytes());
    }
    for field in [0xffff, kind, 0xffff, id, 0, 0, 0, language] {
        file.extend_from_slice(&field.to_le_bytes());
    }
    file.extend_from_slice(&[0; 8]);
    file.extend_from_slice(data);
    align(file);
}

fn version_info() -> Vec<u8> {
    let version = env!("CARGO_PKG_VERSION");
    let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>().unwrap();
    let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap();
    let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u32>().unwrap();
    let fixed: Vec<u8> = [
        0xFEEF04BD,
        0x00010000,
        (major << 16) | minor,
        patch << 16,
        (major << 16) | minor,
        patch << 16,
        0x3f,
        0,
        0x00040004,
        1,
        0,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let strings = [
        ("FileDescription", APP_NAME),
        ("ProductName", APP_NAME),
        ("OriginalFilename", "G435 Battery.exe"),
        ("FileVersion", version),
        ("ProductVersion", version),
    ]
    .map(|(key, value)| version_block(key, true, &utf16(value), &[]));
    let table = version_block("040904B0", true, &[], &strings);
    let string_info = version_block("StringFileInfo", true, &[], &[table]);
    let translation = version_block("Translation", false, &[0x09, 0x04, 0xb0, 0x04], &[]);
    let var_info = version_block("VarFileInfo", true, &[], &[translation]);
    version_block("VS_VERSION_INFO", false, &fixed, &[string_info, var_info])
}

fn version_block(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut block = vec![0; 2];
    let value_length = if text { value.len() / 2 } else { value.len() };
    block.extend_from_slice(&(value_length as u16).to_le_bytes());
    block.extend_from_slice(&u16::from(text).to_le_bytes());
    block.extend_from_slice(&utf16(key));
    align(&mut block);
    block.extend_from_slice(value);
    for child in children {
        align(&mut block);
        block.extend_from_slice(child);
    }
    let length = block.len() as u16;
    block[..2].copy_from_slice(&length.to_le_bytes());
    block
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn align(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}
