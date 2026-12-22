//! Direct tests for the `string_id!` newtypes in `surface.rs`: conversions,
//! `Display`, the transparent serde wire shape, and ordering/hash semantics.

use std::collections::HashSet;

use ocean_agent_sdk::surface::{CanvasId, ComponentId, EdgeId, PatchId, SurfaceId};

macro_rules! string_id_tests {
    ($($module:ident => $ty:ident),+ $(,)?) => {$(
        mod $module {
            use super::*;

            #[test]
            fn new_and_as_str_borrow_the_text() {
                let id = $ty::new("x");
                assert_eq!(id.as_str(), "x");
                assert_eq!($ty::new(String::from("owned")).as_str(), "owned");
                assert_eq!(id.0, "x");
            }

            #[test]
            fn into_inner_returns_the_owned_string() {
                let inner: String = $ty::new("canvas:main").into_inner();
                assert_eq!(inner, "canvas:main");
                assert_eq!($ty::new("").into_inner(), String::new());
            }

            #[test]
            fn from_string_and_str_equal_new() {
                assert_eq!($ty::from(String::from("x")), $ty::new("x"));
                assert_eq!($ty::from("x"), $ty::new("x"));
                let id: $ty = "y".into();
                assert_eq!(id.as_str(), "y");
                assert_ne!($ty::from("x"), $ty::from("y"));
            }

            #[test]
            fn display_prints_the_bare_string() {
                assert_eq!($ty::new("x").to_string(), "x");
                assert_eq!(format!("{}", $ty::new("a b:c")), "a b:c");
                assert_eq!(format!("[{}]", $ty::new("")), "[]");
            }

            #[test]
            fn serde_is_transparent_and_roundtrips() {
                let id = $ty::new("x");
                let json = serde_json::to_string(&id).unwrap();
                assert_eq!(json, "\"x\"");
                assert_eq!(serde_json::from_str::<$ty>(&json).unwrap(), id);
                assert_eq!(serde_json::from_str::<$ty>("\"brief-1\"").unwrap().as_str(), "brief-1");
                // Not a tuple-struct object on the wire.
                assert!(serde_json::from_str::<$ty>("{\"0\":\"x\"}").is_err());
            }

            #[test]
            fn equality_hash_and_ordering_follow_the_inner_string() {
                let mut set = HashSet::new();
                assert!(set.insert($ty::new("same")));
                assert!(!set.insert($ty::from("same")));
                assert!(set.insert($ty::new("other")));
                assert_eq!(set.len(), 2);
                assert!(set.contains(&$ty::from(String::from("same"))));

                assert!($ty::new("a") < $ty::new("b"));
                assert_eq!($ty::new("a").cmp(&$ty::new("a")), std::cmp::Ordering::Equal);
                let mut ids = vec![$ty::new("c"), $ty::new("a"), $ty::new("b")];
                ids.sort();
                let sorted: Vec<&str> = ids.iter().map($ty::as_str).collect();
                assert_eq!(sorted, ["a", "b", "c"]);
            }
        }
    )+};
}

string_id_tests! {
    surface_id => SurfaceId,
    canvas_id => CanvasId,
    component_id => ComponentId,
    patch_id => PatchId,
    edge_id => EdgeId,
}
