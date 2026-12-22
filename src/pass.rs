//! A scan consists of several passes. Each one stands for a different kind of visitor.

use serde::Serialize;

/// What has the visitor done with the cookie banner?
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Moment {
    /// Nothing yet
    BeforeConsent,
    Rejected,
    Accepted,
}

impl Moment {
    pub(crate) fn choice(self) -> Option<Choice> {
        match self {
            Self::BeforeConsent => None,
            Self::Rejected => Some(Choice::Reject),
            Self::Accepted => Some(Choice::Accept),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Accept,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Device {
    Desktop,
    Mobile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Pass {
    pub(crate) moment: Moment,
    pub(crate) device: Device,
}

impl Pass {
    /// Also discovers new pages, therefore it runs first.
    pub(crate) const FIRST: Self = Self::new(Moment::BeforeConsent, Device::Desktop);
    /// The desktop visits every page, the phone one page per layout.
    pub(crate) const OTHERS: [Self; 4] = [
        Self::new(Moment::Rejected, Device::Desktop),
        Self::new(Moment::Accepted, Device::Desktop),
        Self::new(Moment::BeforeConsent, Device::Mobile),
        Self::new(Moment::Accepted, Device::Mobile),
    ];

    const fn new(moment: Moment, device: Device) -> Self {
        Self { moment, device }
    }
}
