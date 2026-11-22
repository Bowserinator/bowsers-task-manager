//! Application icons for list rows: the real picture when one exists, a letter tile otherwise.
use crate::AppIconData;
use btm_core::process::ProcessRow;
use btm_core::providers::StartupEntry;
use btm_core::traits::AppIcons;
use slint::Image;
use std::collections::HashMap;
use std::path::PathBuf;

pub struct IconCache {
    provider: Option<Box<dyn AppIcons>>,
    images: HashMap<PathBuf, Option<Image>>,
}

impl IconCache {
    pub fn new(provider: Option<Box<dyn AppIcons>>) -> Self {
        IconCache { provider, images: HashMap::new() }
    }

    pub fn set_prioritize_icon_theme_dirs(&mut self, on: bool) {
        if let Some(provider) = &mut self.provider {
            provider.set_prioritize_icon_theme_dirs(on);
        }
    }

    /// `letter` and `tint` describe the tile shown when the process has no picture.
    pub fn for_process(&mut self, p: Option<&ProcessRow>, letter: &str, tint: i32) -> AppIconData {
        let path = p.and_then(|p| self.provider.as_ref()?.for_process(p));
        self.data(path, letter, tint)
    }

    pub fn for_startup(&mut self, e: Option<&StartupEntry>, letter: &str, tint: i32) -> AppIconData {
        let path = e.and_then(|e| self.provider.as_ref()?.for_startup(e));
        self.data(path, letter, tint)
    }

    pub fn process_details(&mut self, p: &ProcessRow) -> (String, String) {
        let Some(icon) = self.provider.as_ref().and_then(|provider| provider.process_icon(p)) else {
            return ("—".into(), "Letter tile (no icon found)".into());
        };
        let path = icon.path.display().to_string();
        let source = if self.image(icon.path).is_some() {
            icon.source
        } else {
            format!("Letter tile (failed to load icon from {})", icon.source)
        };
        (path, source)
    }

    fn data(&mut self, path: Option<PathBuf>, letter: &str, tint: i32) -> AppIconData {
        let image = path.and_then(|p| self.image(p));
        AppIconData { letter: letter.into(), tint, has_image: image.is_some(), image: image.unwrap_or_default() }
    }

    fn image(&mut self, path: PathBuf) -> Option<Image> {
        self.images.entry(path.clone()).or_insert_with(|| Image::load_from_path(&path).ok()).clone()
    }
}
