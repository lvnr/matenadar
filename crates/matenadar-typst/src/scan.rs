//! Finding fonts on disk: what typst-kit's `scan` and `system` find, in the same order, with
//! the files read on all cores. A machine may have thousands of them, and reading one after
//! another is most of what a short run takes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use fontdb::{Database, FaceInfo, Source};
use rayon::prelude::*;
use typst::text::FontInfo;
use typst_kit::fonts::FontPath;

type Found = Vec<(FontPath, FontInfo)>;

/// The fonts in a folder and in those under it.
pub(crate) fn folder(dir: &Path) -> Found {
    let mut files = Vec::new();
    font_files(dir, &mut HashSet::new(), &mut files);
    read(&files)
}

/// The fonts where the system has them.
#[cfg(target_os = "macos")]
pub(crate) fn system() -> Found {
    let (mut seen, mut files) = (HashSet::new(), Vec::new());
    let mut add = |dir: &Path| font_files(dir, &mut seen, &mut files);
    add("/Library/Fonts".as_ref());
    add("/System/Library/Fonts".as_ref());
    // Those the system has downloaded.
    for entry in std::fs::read_dir("/System/Library/AssetsV2").into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("com_apple_MobileAsset_Font") {
            add(&entry.path());
        }
    }
    add("/Network/Library/Fonts".as_ref());
    if let Ok(home) = std::env::var("HOME") {
        add(&Path::new(&home).join("Library/Fonts"));
    }
    files.extend(adobe_files("."));
    read(&files)
}

/// The fonts where the system has them, which takes fontdb to know: only their faces are read
/// on all cores.
#[cfg(not(target_os = "macos"))]
pub(crate) fn system() -> Found {
    let mut found = Database::new();
    found.load_system_fonts();
    let faces: Vec<&FaceInfo> = found.faces().collect();
    #[allow(unused_mut)]
    let mut fonts: Found = faces.par_iter().filter_map(|face| face_of(&found, face)).collect();
    #[cfg(target_os = "windows")]
    fonts.extend(read(&adobe_files("")));
    fonts
}

/// Adds the font files in a folder and in those under it, as fontdb does: links are followed,
/// and from the first one on no file is taken twice.
fn font_files(dir: &Path, seen: &mut HashSet<PathBuf>, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let (mut path, Ok(mut kind)) = (entry.path(), entry.file_type()) else { continue };
        let link = kind.is_symlink();
        if link {
            let (Ok(target), Ok(place)) = (std::fs::metadata(&path), std::fs::canonicalize(&path)) else { continue };
            (path, kind) = (place, target.file_type());
        }
        if (link || !seen.is_empty()) && !seen.insert(path.clone()) {
            continue;
        }
        if kind.is_dir() {
            font_files(&path, seen, files);
        } else if kind.is_file()
            && let Some("ttf" | "ttc" | "TTF" | "TTC" | "otf" | "otc" | "OTF" | "OTC") = path.extension().and_then(|e| e.to_str())
        {
            files.push(path);
        }
    }
}

/// The files of the fonts Adobe's programs have activated, where typst-kit looks for them.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn adobe_files(prefix: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Some(data) = dirs::data_dir() else { return files };
    for folder in [format!("CoreSync/plugins/livetype/{prefix}r"), format!("{prefix}User Owned Fonts")] {
        let Ok(entries) = std::fs::read_dir(data.join("Adobe").join(folder)) else { break };
        files.extend(entries.flatten().filter(|e| e.metadata().is_ok_and(|m| m.is_file())).map(|e| e.path()));
    }
    files
}

/// The faces in font files, in the files' order.
fn read(files: &[PathBuf]) -> Found {
    let faces = |file: &PathBuf| {
        let mut found = Database::new();
        found.load_font_file(file).ok();
        found.faces().filter_map(|face| face_of(&found, face)).collect::<Found>()
    };
    files.par_iter().flat_map_iter(faces).collect()
}

fn face_of(found: &Database, face: &FaceInfo) -> Option<(FontPath, FontInfo)> {
    let (Source::File(path) | Source::SharedFile(path, _)) = &face.source else { return None };
    let info = found.with_face_data(face.id, FontInfo::new)??;
    Some((FontPath { path: path.clone(), index: face.index }, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_same(ours: &[(FontPath, FontInfo)], theirs: impl Iterator<Item = (FontPath, FontInfo)>) {
        let theirs: Vec<_> = theirs.collect();
        assert_eq!(ours.len(), theirs.len());
        for ((path, info), (their_path, their_info)) in ours.iter().zip(&theirs) {
            assert_eq!((&path.path, path.index), (&their_path.path, their_path.index));
            assert!(info == their_info, "{path:?}");
        }
    }

    #[test]
    fn the_systems_fonts_are_those_typst_finds() {
        assert_same(&system(), typst_kit::fonts::system());
    }

    #[test]
    #[cfg(feature = "embedded-fonts")]
    fn a_folders_fonts_are_those_typst_finds() {
        let dir = std::env::temp_dir().join(format!("matenadar-scan-{}", std::process::id()));
        let inner = dir.join("more/and more");
        std::fs::create_dir_all(&inner).unwrap();
        for (i, (font, _)) in typst_kit::fonts::embedded().take(6).enumerate() {
            let folder = if i % 2 == 0 { &dir } else { &inner };
            std::fs::write(folder.join(format!("{i}.otf")), font.data()).unwrap();
            std::fs::write(folder.join(format!("{i}.txt")), font.data()).unwrap();
        }
        std::fs::write(dir.join("broken.ttf"), b"no font").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&inner, dir.join("again")).unwrap();
        let ours = folder(&dir);
        assert!(ours.len() >= 6, "{} faces", ours.len());
        assert_same(&ours, typst_kit::fonts::scan(&dir));
        assert!(folder(&dir.join("nowhere")).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
