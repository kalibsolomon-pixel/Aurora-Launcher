//! Packs the bundled Material Symbols table into the binary catalogs `src/lib.rs` reads at runtime.

use std::fs;
use std::path::PathBuf;

fn main() {
    pack_material_symbols();
}

/// Packs the Material Symbols table from `data/symbols_data.rs`
/// into two uncompressed binary tables (`symbols_paths.bin` for icon rendering
/// and `symbols_search.bin` for icon-picker tags/categories/popularity).
/// Keeping them uncompressed avoids high-entropy blobs in `.rdata` (which
/// trigger unsigned-binary ML false positives in Windows Defender) and skips
/// runtime decompression; the NSIS installer compresses them for distribution.
fn pack_material_symbols() {
    let source_path = "data/symbols_data.rs";
    println!("cargo:rerun-if-changed={source_path}");
    let src = fs::read_to_string(source_path).expect("symbols_data.rs must exist");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));

    let mut categories: Vec<String> = Vec::new();
    let mut in_categories = false;
    let mut path_entries: Vec<(String, String)> = Vec::new();
    let mut search_entries: Vec<(String, u8, u32)> = Vec::new();

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("pub static CATEGORIES:") {
            in_categories = true;
            continue;
        }
        if in_categories {
            if trimmed == "];" {
                in_categories = false;
                continue;
            }
            if let Some((cat, _)) = parse_rust_str(trimmed) {
                categories.push(cat);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("    (") {
            let (name, rest) = parse_rust_str(rest).expect("symbol name");
            let rest = rest.strip_prefix(", ").expect("comma after name");
            let (tags, rest) = parse_rust_str(rest).expect("symbol tags");
            let rest = rest.strip_prefix(", ").expect("comma after tags");
            let (cat_str, rest) = rest.split_once(", ").expect("comma after category");
            let category: u8 = cat_str.parse().expect("category u8");
            let (pop_str, rest) = rest.split_once(", ").expect("comma after popularity");
            let popularity: u32 = pop_str.parse().expect("popularity u32");
            let (svg_path, _) = parse_rust_str(rest).expect("symbol path");
            path_entries.push((name, svg_path));
            search_entries.push((tags, category, popularity));
        }
    }

    assert!(
        path_entries.len() > 3000 && path_entries.len() == search_entries.len(),
        "unexpected Material Symbols entry count: {}",
        path_entries.len()
    );

    // Emit CATEGORIES constant directly so it remains a zero-cost &'static [&'static str].
    let mut cat_rs = String::from("pub static CATEGORIES: &[&str] = &[\n");
    for cat in &categories {
        cat_rs.push_str("    ");
        cat_rs.push_str(&format!("{cat:?}"));
        cat_rs.push_str(",\n");
    }
    cat_rs.push_str("];\n");
    fs::write(out_dir.join("symbols_categories.rs"), cat_rs).expect("write categories");

    // Pack paths blob with an upfront u32 offset table so `path(name)` can binary-search
    // directly on the static bytes (~48 KiB touched) without scanning all 2.85 MiB at startup:
    //   u32 count
    //   [u32; count] byte offsets from start of blob to each record
    //   records: u16 name_len, name, u16 path_len, path
    let count = path_entries.len();
    let header_len = 4 + count * 4;
    let mut raw_paths = Vec::with_capacity(header_len + 2_400_000);
    raw_paths.extend_from_slice(&(count as u32).to_le_bytes());
    raw_paths.resize(header_len, 0);
    for (index, (name, svg_path)) in path_entries.iter().enumerate() {
        let offset = u32::try_from(raw_paths.len()).expect("symbols paths blob fits in u32");
        let slot = 4 + index * 4;
        raw_paths[slot..slot + 4].copy_from_slice(&offset.to_le_bytes());
        let nb = name.as_bytes();
        let pb = svg_path.as_bytes();
        raw_paths.extend_from_slice(&(u16::try_from(nb.len()).expect("name len")).to_le_bytes());
        raw_paths.extend_from_slice(nb);
        raw_paths.extend_from_slice(&(u16::try_from(pb.len()).expect("path len")).to_le_bytes());
        raw_paths.extend_from_slice(pb);
    }
    fs::write(out_dir.join("symbols_paths.bin"), &raw_paths).expect("write symbols paths blob");

    // Pack search blob: u32 count, then per entry: u8 category, u32 popularity, u16 tags_len, tags.
    let mut raw_search = Vec::with_capacity(1_400_000);
    raw_search.extend_from_slice(&(search_entries.len() as u32).to_le_bytes());
    for (tags, category, popularity) in &search_entries {
        let tb = tags.as_bytes();
        raw_search.push(*category);
        raw_search.extend_from_slice(&popularity.to_le_bytes());
        raw_search.extend_from_slice(&(u16::try_from(tb.len()).expect("tags len")).to_le_bytes());
        raw_search.extend_from_slice(tb);
    }
    fs::write(out_dir.join("symbols_search.bin"), &raw_search).expect("write symbols search blob");
}

fn parse_rust_str(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, &rest[idx + 1..])),
            '\\' => {
                let (_, escaped) = chars.next()?;
                match escaped {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}
