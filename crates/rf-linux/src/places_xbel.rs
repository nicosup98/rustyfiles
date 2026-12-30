//! Reads KDE / Dolphin's bookmarked folders from `$XDG_DATA_HOME/user-places.xbel`
//! so places pinned in Plasma appear in RustyFiles' sidebar too.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub title: String,
    pub path: PathBuf,
}

pub fn xbel_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("user-places.xbel"))
}

pub fn load() -> Vec<Place> {
    let Some(path) = xbel_path() else { return Vec::new() };
    let Ok(xml) = std::fs::read_to_string(path) else { return Vec::new() };
    parse_xbel(&xml)
}

pub(crate) fn parse_xbel(xml: &str) -> Vec<Place> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("bookmark")) {
        let Some(href) = node.attribute("href") else { continue };
        let Some(path) = crate::recent::file_uri_path(href) else { continue };
        if is_hidden_or_system(&node) {
            continue;
        }
        let title = node
            .children()
            .find(|c| c.has_tag_name("title"))
            .and_then(|c| c.text())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .unwrap_or_else(|| default_title(&path));
        if !title.is_empty() && !out.iter().any(|p: &Place| p.path == path) {
            out.push(Place { title, path });
        }
    }
    out
}

fn is_hidden_or_system(bookmark: &roxmltree::Node<'_, '_>) -> bool {
    for meta in bookmark.descendants().filter(|n| n.has_tag_name("metadata")) {
        for child in meta.children() {
            if (child.has_tag_name("IsHidden") || child.has_tag_name("isSystemItem"))
                && child.text().is_some_and(|t| t.trim().eq_ignore_ascii_case("true"))
            {
                return true;
            }
        }
    }
    false
}

fn default_title(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_visible_local_bookmarks_and_skips_hidden_system_and_virtual() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel>
  <bookmark href="file:///home/user">
    <title>Home</title>
    <info>
      <metadata owner="http://www.kde.org">
        <isSystemItem>true</isSystemItem>
      </metadata>
    </info>
  </bookmark>
  <bookmark href="file:///home/user/Projects">
    <title>Projects</title>
    <info>
      <metadata owner="http://www.kde.org">
        <isSystemItem>false</isSystemItem>
      </metadata>
    </info>
  </bookmark>
  <bookmark href="file:///home/user/My%20Docs">
  </bookmark>
  <bookmark href="file:///home/user/Secret">
    <title>Secret</title>
    <info>
      <metadata owner="http://www.kde.org">
        <IsHidden>true</IsHidden>
      </metadata>
    </info>
  </bookmark>
  <bookmark href="trash:/">
    <title>Trash</title>
  </bookmark>
</xbel>"#;
        let places = parse_xbel(xml);
        assert_eq!(
            places,
            vec![
                Place { title: "Projects".into(), path: PathBuf::from("/home/user/Projects") },
                Place { title: "My Docs".into(), path: PathBuf::from("/home/user/My Docs") },
            ]
        );
    }
}
