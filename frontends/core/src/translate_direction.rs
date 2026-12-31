//! The voice translation direction the frontend sends with each press (decision 0066, plan step 5).
//!
//! The direction is the setting `voice-translate` (`off`, or one entry of `voice-translate-directions`), written by the toolbar button and the settings page and read here on every press, so a change takes
//! effect on the next press and survives a restart. The reading rules (loose reading, a choice that is no longer in the list counts as off) live in `pinshuo-config`; this module only finds the directory and
//! turns the answer into what goes on the wire: a code such as `zh-en`, or the empty string for off.
//!
//! Also the one-line hint for a translation that did not happen, from the `TranslationStatus` of the final result. The reason travels as a status only, so the hint never holds text.

use pinshuo_config::settings::{Store, VOICE_TRANSLATE_DIRECTIONS};
use pinshuo_config::translate::parse_directions;
use pinshuo_proto::client::TranslationStatus;

use crate::config_files::config_directory;

/// The direction to send with a press: `<source>-<target>`, or empty for off (also when the setting cannot be read: translation is never a reason to fail a press).
pub fn read_translate_direction() -> String {
    config_directory().map(|dir| direction_in(&Store::new(dir))).unwrap_or_default()
}

/// The direction to use when translation is switched on for one sentence while it is off (decision 0090): the first of `voice-translate-directions`.
pub(crate) fn first_translate_direction() -> Option<String> {
    let value = Store::new(config_directory()?).get(&VOICE_TRANSLATE_DIRECTIONS).ok()?.value;
    parse_directions(&value).0.first().map(|d| d.code())
}

/// The same for a given settings store (tests).
pub fn direction_in(store: &Store) -> String {
    store.translate_direction().ok().flatten().map(|d| d.code()).unwrap_or_default()
}

/// What to tell the person about a translation that was asked for and did not happen, or `None` when nothing needs saying: translation was off, or it worked, or the status is one this frontend does not know
/// (a newer Gateway; an unknown status is ignored, not guessed at).
pub fn untranslated_hint(status: i32) -> Option<&'static str> {
    match TranslationStatus::try_from(status).ok()? {
        TranslationStatus::Skipped => Some("未翻译"),
        TranslationStatus::TimedOut => Some("未翻译:超时"),
        TranslationStatus::Failed => Some("未翻译:出错"),
        TranslationStatus::Unspecified | TranslationStatus::Applied => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_config::settings::VOICE_TRANSLATE;

    #[test]
    fn off_by_default_and_the_chosen_direction_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert_eq!(direction_in(&store), "");
        store.set(&VOICE_TRANSLATE, "en-zh").unwrap();
        assert_eq!(direction_in(&store), "en-zh");
        store.set(&VOICE_TRANSLATE, "off").unwrap();
        assert_eq!(direction_in(&store), "");
    }

    #[test]
    fn a_direction_that_left_the_list_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.set(&VOICE_TRANSLATE, "zh-en").unwrap();
        store.set(&VOICE_TRANSLATE_DIRECTIONS, "en-zh").unwrap();
        assert_eq!(direction_in(&store), "");
    }

    #[test]
    fn a_hand_written_file_is_read_loosely_and_junk_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::write(dir.path().join("voice-translate"), " ZH-EN \n").unwrap();
        assert_eq!(direction_in(&store), "zh-en");
        std::fs::write(dir.path().join("voice-translate"), "klingon\n").unwrap();
        assert_eq!(direction_in(&store), "");
    }

    #[test]
    fn only_a_translation_that_was_asked_for_and_did_not_happen_gets_a_hint() {
        assert_eq!(untranslated_hint(TranslationStatus::Unspecified as i32), None);
        assert_eq!(untranslated_hint(TranslationStatus::Applied as i32), None);
        assert!(untranslated_hint(TranslationStatus::Skipped as i32).is_some());
        assert!(untranslated_hint(TranslationStatus::TimedOut as i32).is_some());
        assert!(untranslated_hint(TranslationStatus::Failed as i32).is_some());
        assert_eq!(untranslated_hint(99), None, "a status from a newer Gateway is ignored");
    }
}
