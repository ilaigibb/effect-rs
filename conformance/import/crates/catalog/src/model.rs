use rsfx::schema::Schema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
pub struct GameVersion {
    pub id: String,
    pub stable: bool,
}
