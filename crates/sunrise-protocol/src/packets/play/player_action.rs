//! `ServerboundPlayerActionPacket.Action` (26.4), shared by the client and the server.
use crate::{
    Error, Result,
    buf::{Codec, Reader},
    retained::OwnedHeap,
};
use sunrise_core::vanilla_bytes::Writer;

/// The action of a [`super::PlayerAction`], in wire order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum PlayerActionKind {
    StartDestroyBlock,
    ChangeDestroyDirection,
    AbortDestroyBlock,
    StopDestroyBlock,
    DropAllItems,
    DropItem,
    ReleaseUseItem,
    CancelUseItem,
    SwapItemWithOffhand,
    Stab,
}
impl PlayerActionKind {
    pub const ALL: [Self; 10] = [
        Self::StartDestroyBlock,
        Self::ChangeDestroyDirection,
        Self::AbortDestroyBlock,
        Self::StopDestroyBlock,
        Self::DropAllItems,
        Self::DropItem,
        Self::ReleaseUseItem,
        Self::CancelUseItem,
        Self::SwapItemWithOffhand,
        Self::Stab,
    ];
    /// The action at `ordinal`, or `None` where vanilla's `readEnum` throws.
    pub fn from_ordinal(ordinal: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(ordinal).ok()?).copied()
    }
    pub fn ordinal(self) -> i32 {
        self as i32
    }
}
impl OwnedHeap for PlayerActionKind {
    fn owned_heap_bytes(&self) -> usize {
        0
    }
}
impl Codec<Self> for PlayerActionKind {
    fn read(r: &mut Reader) -> Result<Self> {
        let ordinal = r.varint()?;
        Self::from_ordinal(ordinal)
            .ok_or_else(|| Error::new(format!("unknown player action {ordinal}")))
    }
    fn write(v: &Self, w: &mut Writer) {
        w.varint(v.ordinal());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_actions_follow_the_26_4_ordinals_and_refuse_others() {
        for (action, ordinal) in [
            (PlayerActionKind::StartDestroyBlock, 0u8),
            (PlayerActionKind::ReleaseUseItem, 6),
            (PlayerActionKind::CancelUseItem, 7),
            (PlayerActionKind::SwapItemWithOffhand, 8),
            (PlayerActionKind::Stab, 9),
        ] {
            let mut w = Writer::new();
            PlayerActionKind::write(&action, &mut w);
            assert_eq!(w.data, [ordinal]);
            assert_eq!(
                PlayerActionKind::read(&mut Reader::new(&w.data)).unwrap(),
                action
            );
        }
        for (index, action) in PlayerActionKind::ALL.into_iter().enumerate() {
            assert_eq!(action.ordinal(), index as i32);
        }
        assert!(PlayerActionKind::read(&mut Reader::new(&[10])).is_err());
        assert_eq!(PlayerActionKind::from_ordinal(-1), None);
    }
}
