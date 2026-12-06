use super::{Map, Value};
use crate::game_mode::GameMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// A missing mode inherits the working copy or the global default. A game
/// can have an Auto fix choice before it has a translation mode of its own.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct GameSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<GameMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fix: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_language: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointSelection {
    Endpoint,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum TranslatorSelection {
    Endpoint(EndpointSelection),
    Managed { managed: String },
}

// Declare each flat JSON key once. Fields stay optional so a patch never
// freezes the shipped defaults. A malformed scalar keeps its original value
// on disk and callers still get their previous fallback.
macro_rules! settings {
    ($($group:ident : $Group:ident { $($field:ident : $ty:ty),* $(,)? }),* $(,)?) => {
        $(
            #[derive(Clone, Default, PartialEq)]
            pub struct $Group {
                $(pub $field: Option<$ty>,)*
            }
        )*

        #[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
        #[serde(from = "Map<String, Value>", into = "Map<String, Value>")]
        pub struct Settings {
            $(pub $group: $Group,)*
            extra: Map<String, Value>,
        }

        impl From<Map<String, Value>> for Settings {
            fn from(values: Map<String, Value>) -> Self {
                let mut settings = Self::default();
                settings.extend(values);
                settings
            }
        }

        impl From<Settings> for Map<String, Value> {
            fn from(settings: Settings) -> Self {
                let mut values = settings.extra;
                $($(
                    if let Some(value) = settings.$group.$field {
                        values.insert(stringify!($field).into(), serde_json::json!(value));
                    }
                )*)*
                values
            }
        }

        impl Settings {
            /// Read a setting used by a leaf that still accepts raw JSON.
            pub fn extra(&self, key: &str) -> Option<&Value> {
                self.extra.get(key)
            }

            pub fn extend(&mut self, values: impl IntoIterator<Item = (String, Value)>) {
                for (key, value) in values {
                    self.insert(key, value);
                }
            }

            /// Apply a JSON patch from a generic settings control.
            pub fn insert(&mut self, key: String, value: Value) {
                self.extra.remove(&key);
                match key.as_str() {
                    $($(
                        stringify!($field) => {
                            self.$group.$field = serde_json::from_value(value.clone()).ok();
                            if self.$group.$field.is_some() {
                                return;
                            }
                        }
                    )*)*
                    _ => {}
                }
                self.extra.insert(key, value);
            }

            pub fn remove(&mut self, key: &str) {
                self.extra.remove(key);
                match key {
                    $($(stringify!($field) => self.$group.$field = None,)*)*
                    _ => {}
                }
            }

            pub fn contains_key(&self, key: &str) -> bool {
                match key {
                    $($(stringify!($field) if self.$group.$field.is_some() => true,)*)*
                    _ => self.extra.contains_key(key),
                }
            }

            pub fn value(&self, key: &str) -> Option<Value> {
                match key {
                    $($(
                        stringify!($field) if self.$group.$field.is_some() =>
                            self.$group.$field.as_ref().map(|value| serde_json::json!(value)),
                    )*)*
                    _ => self.extra.get(key).cloned(),
                }
            }
        }
    }
}

settings! {
    translation: TranslationSettings {
        source_language: String,
        target_language: String,
        translate_plugin_params: bool,
        translate_plugin_sources: bool,
        translate_script_literals: String,
        batch_strings: i64,
        batch_chars: i64,
        parallel_requests: i64,
        no_thinking: bool,
        thinking_effort: String,
        temperature: f64,
        max_tokens: i64,
    },
    connection: ConnectionSettings {
        translator: TranslatorSelection,
        managed_model: String,
        connections: Vec<crate::connections::Connection>,
        active_connection: String,
        api_url: String,
        api_key: String,
        api_key_endpoint: String,
        model: String,
        endpoint_translation_only: bool,
        connection_key_warning: String,
        timeout: i64,
        accepted_licences: Vec<crate::runtime::LicenceAcceptance>,
    },
    playing: PlayingSettings {
        games: BTreeMap<String, GameSettings>,
        translation_mode: GameMode,
        working_copy: String,
        copy_mode_default: bool,
        auto_fix_default: bool,
        proton: String,
        gamescope: bool,
        gamescope_fullscreen: bool,
        launch_width: i64,
        launch_height: i64,
        launch_refresh: i64,
        game_gpu: String,
        translation_gpu: String,
        cpu_only: bool,
        unity_il2cpp: bool,
    },
    text_fit: TextFitSettings {
        text_fit_min_font_size: i64,
        text_fit_enabled: bool,
        text_backstop_enabled: bool,
        text_fit_messages: bool,
        text_fit_single_line: bool,
        text_fit_multi_line: bool,
    },
    diagnostics: DiagnosticSettings {
        measure_coverage: bool,
        trace_api: bool,
        warn_visible_diagnostics: bool,
        system_check_popup: bool,
        system_check_seen: Vec<Value>,
        keep_activity_log: bool,
        activity_keep_days: i64,
        activity_keep_mb: i64,
    },
    paths: PathSettings {
        library_path: String,
        library_paths: Vec<Value>,
    },
    interface: InterfaceSettings {
        ui_language: String,
        check_for_updates: bool,
    },
}

impl Settings {
    pub fn game(&self, key: &str) -> Option<&GameSettings> {
        self.playing.games.as_ref()?.get(key)
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings").finish_non_exhaustive()
    }
}

impl FromIterator<(String, Value)> for Settings {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(iter: T) -> Self {
        let mut settings = Self::default();
        settings.extend(iter);
        settings
    }
}
