//! Bundled fonts shared across the core engines and the GUI.
//!
//! Each font is embedded once as a `static` byte array so every caller links
//! against a single copy in read-only data instead of duplicating megabytes
//! across crates.

pub static LATIN: [u8; include_bytes!("../../../assets/fonts/RPGMrtLatin.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtLatin.ttf");

pub static CJK: [u8; include_bytes!("../../../assets/fonts/RPGMrtCJK.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtCJK.ttf");

pub static THAI: [u8; include_bytes!("../../../assets/fonts/RPGMrtThai.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtThai.ttf");

pub static ARABIC: [u8; include_bytes!("../../../assets/fonts/RPGMrtArabic.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtArabic.ttf");

pub static HEBREW: [u8; include_bytes!("../../../assets/fonts/RPGMrtHebrew.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtHebrew.ttf");

pub static SYMBOLS: [u8; include_bytes!("../../../assets/fonts/RPGMrtSymbols.ttf").len()] =
    *include_bytes!("../../../assets/fonts/RPGMrtSymbols.ttf");

pub static LICENSE: [u8; include_bytes!("../../../assets/fonts/OFL.txt").len()] =
    *include_bytes!("../../../assets/fonts/OFL.txt");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_font_points_directly_to_shared_static_bytes() {
        let (cjk, license) = crate::engine::mvmz::textfit::display_font("Japanese").unwrap();
        assert!(std::ptr::eq(cjk.as_ptr(), CJK.as_ptr()));
        assert_eq!(cjk.len(), CJK.len());
        assert!(std::ptr::eq(license.as_ptr(), LICENSE.as_ptr()));

        let (latin, _) = crate::engine::mvmz::textfit::display_font("English").unwrap();
        assert!(std::ptr::eq(latin.as_ptr(), LATIN.as_ptr()));

        let (thai, _) = crate::engine::mvmz::textfit::display_font("Thai").unwrap();
        assert!(std::ptr::eq(thai.as_ptr(), THAI.as_ptr()));
    }
}
