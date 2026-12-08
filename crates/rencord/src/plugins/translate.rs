//! Translate: "Translate" on a message opens its text in Google Translate,
//! in the language you pick. (Vencord's Translate shows the translation in
//! the chat; RustCord sends nothing to a translation service itself.)

use crate::{ActionOutcome, Cx, MessageAction, Plugin, PluginMeta, SettingDef};
use discord::model::Message;

pub struct Translate;

impl Plugin for Translate {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "Translate",
            name: "Translate",
            description: "Adds \"Translate\" to the menu of messages with text: it opens the text in Google Translate, in your language.",
            authors: &["RustCord", "MidnightKingg"],
            vencord_equivalent: Some("Translate"),
            default_enabled: false,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::text("target", "Translate into", "A language code, like en, fr, es, de, ar or ja.", "en", false)]
    }

    fn message_actions(&self, _cx: &Cx, msg: &Message) -> Vec<MessageAction> {
        if msg.content.trim().is_empty() {
            return Vec::new();
        }
        vec![MessageAction { id: "translate", label: "Translate".into(), danger: false }]
    }

    fn run_message_action(&mut self, cx: &Cx, action: &str, msg: &mut Message) -> ActionOutcome {
        if action != "translate" || msg.content.trim().is_empty() {
            return ActionOutcome::Nothing;
        }
        ActionOutcome::OpenUrl(translate_url(&cx.settings.text("target"), &msg.content))
    }
}

/// Google Translate for `text`, into `target` (a language code; "en" if it
/// isn't one).
fn translate_url(target: &str, text: &str) -> String {
    let target = target.trim().to_ascii_lowercase();
    let target = if !target.is_empty() && target.len() <= 8 && target.chars().all(|c| c.is_ascii_alphabetic() || c == '-') { target } else { "en".into() };
    // (Long messages are cut so the address stays a size browsers take.)
    let text: String = text.chars().take(4000).collect();
    let encoded: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
    format!("https://translate.google.com/?sl=auto&tl={target}&op=translate&text={encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_goes_to_google_translate_in_your_language() {
        assert_eq!(translate_url("FR", "hello & bye"), "https://translate.google.com/?sl=auto&tl=fr&op=translate&text=hello+%26+bye");
        assert!(translate_url("en&x=1", "hi").contains("tl=en&"), "not a language code: English");
    }
}
