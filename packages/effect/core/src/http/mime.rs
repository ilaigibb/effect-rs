//! `effect/http/Mime`: the type of a file by its extension.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

static TYPES: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
    include_str!("mime_types.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(' '))
        .flat_map(|(kind, extensions)| extensions.split(' ').map(move |ext| (ext, kind)))
        .collect()
});

/// `Mime.getType`: `text/html` for `a/index.HTML`, and `None` for an extension it does not know.
pub fn get_type(path: impl AsRef<Path>) -> Option<&'static str> {
    let extension = path.as_ref().extension()?.to_str()?.to_ascii_lowercase();
    TYPES.get(extension.as_str()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_types_up_as_effect_does() {
        for (path, expected) in [
            ("index.html", Some("text/html")),
            ("styles.css", Some("text/css")),
            ("app.js", Some("text/javascript")),
            ("image.png", Some("image/png")),
            ("document.pdf", Some("application/pdf")),
            ("font.woff2", Some("font/woff2")),
            ("feed.atom", Some("application/atom+xml")),
            ("archive.jar", Some("application/java-archive")),
            ("calendar.ics", Some("text/calendar")),
            ("model.glb", Some("model/gltf-binary")),
            ("scripts/check.py", Some("text/x-python")),
            ("scripts/check.sh", Some("text/x-shellscript")),
            ("feed.xml", Some("application/xml")),
            ("clip.mp4", Some("video/mp4")),
            ("favicon.ico", Some("image/x-icon")),
            ("file.unknown", None),
            ("/directory/file", None),
            ("/dotted.html/file", None),
            ("/directory/INDEX.HTML", Some("text/html")),
            ("PHOTO.JpEg", Some("image/jpeg")),
            ("archive.tar.gz", Some("application/gzip")),
        ] {
            assert_eq!(get_type(path), expected, "{path}");
        }
    }
}
