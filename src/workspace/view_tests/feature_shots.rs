//! Pictures of single features at 2x scale, for reviewing a change on screen.
//! Only the dedicated CI step sets `BAREED_FEATURE_SHOTS`. All mail is made up.
//!
//! Each feature has a file of its own in `feature_shots/` and a line in
//! `FEATURES`. It gets a fresh mailbox for every language and theme.
use super::website_shots::{mailbox, save};
use super::*;
use slint::ComponentHandle;
use std::path::Path;

mod account_switcher;
mod inviting;
mod dropping;
mod searching;
mod filters;
mod leaving;
mod local_items;
mod picking;
mod scroll_bars;
mod shared_look;
mod signing;
mod sorting;
mod sweep_folders;

/// Draws one feature into the folder; the last argument ends each file's name.
type Shoot = fn(&mut View, &Path, &str);
const FEATURES: &[Shoot] = &[list, local_items::draw, sorting::draw, picking::draw, shared_look::draw, signing::draw, filters::draw, searching::draw, inviting::draw, scroll_bars::draw, dropping::draw, sweep_folders::draw, leaving::draw, account_switcher::draw];

#[test]
fn feature_shots() {
    let Some(out) = std::env::var_os("BAREED_FEATURE_SHOTS") else { return };
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    crate::i18n::register_bundled_fonts();
    for (theme, dark, rtl) in
        [("en-light", false, false), ("en-dark", true, false), ("ar-light", false, true), ("ar-dark", true, true)]
    {
        let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        for shoot in FEATURES {
            let mut v = mailbox(rtl, dark, 2.);
            shoot(&mut v, &out, theme);
            v.ui.hide().unwrap();
        }
    }
}

/// The mailbox every other picture starts from.
fn list(v: &mut View, out: &Path, theme: &str) {
    save(v.ui.window(), out, &format!("list-{theme}"));
}
