use serde::{Deserialize, Serialize};
/// Display name without control or bidirectional formatting characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ClientName(String);

impl ClientName {
    /// Clean a name supplied by a Client.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self(name.chars().filter(|c| !c.is_control() && !matches!(c,
            '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'
        )).take(64).collect())
    }

    /// Text safe to display.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ClientName {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::new(&String::deserialize(d)?))
    }
}
