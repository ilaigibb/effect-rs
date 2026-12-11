//! Two types whose home is Rust share the name `Id`, each in its own module. Their shapes differ,
//! so Rust that got the wrong one back from a contract would not compile.

pub mod a {
    use rsfx::schema::Schema;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct Id(pub String);
}

pub mod b {
    use rsfx::schema::Schema;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct Id(pub u32);
}
