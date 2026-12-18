use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StageKind {
    Vertex,
    TessControl,
    TessEvaluation,
    Geometry,
    Fragment,
    Compute,
}

impl StageKind {
    #[inline]
    pub const fn bit(self) -> u8 {
        match self {
            Self::Vertex => 1 << 0,
            Self::TessControl => 1 << 1,
            Self::TessEvaluation => 1 << 2,
            Self::Geometry => 1 << 3,
            Self::Fragment => 1 << 4,
            Self::Compute => 1 << 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StageMask(pub u8);

impl StageMask {
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn from_stage(stage: StageKind) -> Self {
        Self(stage.bit())
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn contains(self, stage: StageKind) -> bool {
        (self.0 & stage.bit()) != 0
    }

    #[inline]
    pub fn insert(&mut self, stage: StageKind) {
        self.0 |= stage.bit();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Profile {
    Core,
    #[default]
    Compatibility,
    Es,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VersionDirective {
    pub number: u32,
    pub profile: Profile,
    pub span: Span,
}

impl Default for VersionDirective {
    fn default() -> Self {
        Self {
            number: 110,
            profile: Profile::Compatibility,
            span: Span::SYNTHETIC,
        }
    }
}

impl VersionDirective {
    #[inline]
    pub const fn is_compatibility(self) -> bool {
        self.number < 150 || matches!(self.profile, Profile::Compatibility)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtensionBehavior {
    Require,
    Enable,
    Warn,
    Disable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionDirective {
    pub name: String,
    pub behavior: ExtensionBehavior,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PragmaDirective {
    pub text: String,
    pub span: Span,
}
