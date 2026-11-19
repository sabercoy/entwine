//! `iconUrl`: where an app's icon is fetched from (see `App::icon_url`).
//! It can be:
//!
//! - a web address, `https://…` or `http://…`;
//! - a path on this computer or a drive connected to it, `/mnt/nas/…`,
//!   `~/Pictures/…` or `file:///…`;
//! - any other address GIO can open, as the Files app does: `smb://…`,
//!   `sftp://…` (usually once that share has been opened in Files);
//! - in a recipe file, a path relative to the recipe's folder (see
//!   `relative_to`), so a recipe and its icon can be shared together.

use std::path::Path;

use glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gio, glib};
use soup::prelude::*;

use crate::files;

/// The biggest icon fetched: an icon is small, and anything bigger is
/// something else.
const MAX_SIZE: usize = 10 << 20;

/// `url`, if it's a path relative to the folder a recipe was read from,
/// as a full path; else as it is.
pub fn relative_to(url: &str, folder: &Path) -> String {
    let url = url.trim();
    if has_scheme(url) || url.starts_with('/') || url.starts_with('~') {
        return url.to_string();
    }
    folder.join(url).display().to_string()
}

/// `https://`, `file://`, `smb://`...
fn has_scheme(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// Fetch the icon at `url`, ready to save (see `files::icon_image`), or
/// say why it can't be.
pub async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let url = url.trim();
    let bytes = if url.starts_with("https://") || url.starts_with("http://") { download(url).await? } else { read(url).await? };
    files::icon_image(&bytes).ok_or_else(|| "it isn't an image that can be used as an icon".to_string())
}

async fn download(url: &str) -> Result<Vec<u8>, String> {
    let message = soup::Message::new("GET", url).map_err(|e| e.to_string())?;
    let input = crate::releases::session().send_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    if message.status() != soup::Status::Ok {
        return Err(format!("the server answered “{} {}”", message.status().into_glib(), message.reason_phrase().unwrap_or_default()));
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = input.read_bytes_future(64 * 1024, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
        if chunk.is_empty() {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_SIZE {
            return Err(too_big());
        }
    }
}

async fn read(url: &str) -> Result<Vec<u8>, String> {
    let file = if has_scheme(url) {
        gio::File::for_uri(url)
    } else if let Some(rest) = url.strip_prefix("~/") {
        gio::File::for_path(glib::home_dir().join(rest))
    } else if url.starts_with('/') {
        gio::File::for_path(url)
    } else {
        return Err("it's neither a web address nor a full path".into());
    };
    let info = file
        .query_info_future(gio::FILE_ATTRIBUTE_STANDARD_SIZE, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
        .await
        .map_err(|e| e.message().to_string())?;
    if info.size() as usize > MAX_SIZE {
        return Err(too_big());
    }
    let (bytes, _) = file.load_bytes_future().await.map_err(|e| e.message().to_string())?;
    Ok(bytes.to_vec())
}

fn too_big() -> String {
    format!("it's over {}, too big for an icon", glib::format_size(MAX_SIZE as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recipes_own_paths_are_read_from_its_folder() {
        let folder = Path::new("/media/share/recipes");
        assert_eq!(relative_to("krokiet.svg", folder), "/media/share/recipes/krokiet.svg");
        assert_eq!(relative_to("icons/k.png", folder), "/media/share/recipes/icons/k.png");
        for kept in ["https://x.org/k.svg", "/mnt/nas/k.svg", "~/k.svg", "smb://nas/icons/k.svg", "file:///k.svg"] {
            assert_eq!(relative_to(kept, folder), kept);
        }
    }

    /// Run a future to completion on a GLib main loop of its own (tests run
    /// at the same time, on other threads).
    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }

    #[test]
    fn icons_are_fetched_from_paths_and_checked() {
        let dir = std::env::temp_dir().join(format!("entwine-icon-url-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;
        std::fs::write(dir.join("icon.svg"), svg).unwrap();
        std::fs::write(dir.join("page.html"), b"<html><body><svg></svg></body></html>").unwrap();
        let path = dir.join("icon.svg").display().to_string();

        assert_eq!(run(fetch(&path)).unwrap(), svg, "an SVG as it is");
        assert_eq!(run(fetch(&format!("file://{path}"))).unwrap(), svg);
        assert!(run(fetch(&dir.join("page.html").display().to_string())).unwrap_err().contains("isn't an image"));
        assert!(run(fetch(&dir.join("gone.svg").display().to_string())).is_err());
        assert!(run(fetch("icon.svg")).unwrap_err().contains("full path"), "relative, with no recipe folder");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
