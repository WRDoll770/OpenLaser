use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! id {
    ($($name:ident),*) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            #[allow(clippy::new_without_default)] // a random default would be surprising
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }
    )*};
}

id!(ShapeId, SongId, CueId, InterfaceId, LaserId, RoomZoneId);
