use serde::Deserialize;

/// What a filler is about. Any other word reads as `generic`: a package of
/// before the folders may hold a literal phrase here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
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
