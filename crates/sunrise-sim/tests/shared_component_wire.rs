//! A shared component value on the wire. Installing component ids is process-wide, so it has its
//! own test binary.
use sunrise_core::nbt::Tag;
use sunrise_items::items::ItemStack;
use sunrise_protocol::item::{Component, custom};
use sunrise_sim::lan::guest::stack_to_network;

struct Charge;
impl mod_api::Component for Charge {
    type Value = i32;
    fn id(&self) -> &str {
        "test:charge"
    }
    fn decode(&self, value: &Tag) -> Option<i32> {
        match value {
            Tag::Int(value) => Some(*value),
            _ => None,
        }
    }
    fn encode(&self, value: i32) -> Tag {
        Tag::Int(value)
    }
}

#[test]
fn a_shared_value_is_sent_as_it_is_now() {
    custom::install(122, vec!["test:charge".into()], vec![]).unwrap();
    mod_api::testing::with_shared_components(&["test:charge"], || {
        let mut stack = ItemStack::new("minecraft:stone", 1);
        stack.data_mut().set_other("test:charge", Some(Tag::Int(1)));
        let sent = |stack: &ItemStack| {
            let net = stack_to_network(|_| 1, |_, name| custom::id(name), &Some(stack.clone()));
            net.unwrap().added
        };
        assert_eq!(sent(&stack), [(122, Component::Nbt(Tag::Int(1)))]);
        let shared = stack.data().unwrap().shared().get("test:charge").unwrap();
        shared
            .mutate(&mut mod_api::testing::FakeHost::new(), &Charge, |charge| {
                *charge = 2;
            })
            .unwrap();
        assert_eq!(sent(&stack), [(122, Component::Nbt(Tag::Int(2)))]);
    });
}
