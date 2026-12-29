use serde::{Deserialize, Serialize};

/// What a filler is about. Any other word reads as `generic`, so a route
/// saved with a literal phrase, as routes once were, still loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", from = "String")]
pub enum Category {
    Search,
    Music,
    Action,
    Generic,
    /// A tool fast enough to need none.
    None,
}

impl From<String> for Category {
    fn from(word: String) -> Self {
        match word.as_str() {
            "search" => Self::Search,
            "music" => Self::Music,
            "action" => Self::Action,
            "none" => Self::None,
            _ => Self::Generic,
        }
    }
}

impl Category {
    pub fn key(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Music => "music",
            Self::Action => "action",
            Self::Generic => "generic",
            Self::None => "none",
        }
    }
}
