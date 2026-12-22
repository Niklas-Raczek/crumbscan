//! Behaves like a human on a page: moves the mouse, scrolls, presses a key.
//!
//! Many websites only load trackers after the first sign of life. There are no clicks, on
//! purpose: a click could order, submit or delete something. The only exception is the
//! button of a cookie banner.

use super::Options;
use crate::pass::Device;
use anyhow::{Context, Result, anyhow};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::emulation::{
    SetDeviceMetricsOverrideParams, SetFocusEmulationEnabledParams, SetTimezoneOverrideParams,
    SetTouchEmulationEnabledParams, SetUserAgentOverrideParams, UserAgentBrandVersion,
    UserAgentMetadata,
};
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams, DispatchMouseEventType,
    DispatchTouchEventParams, DispatchTouchEventType, MouseButton, TouchPoint,
};
use std::time::Duration;
use tokio::time::sleep;

pub(super) async fn become_visitor(
    page: &Page,
    device: Device,
    version: &str,
    options: &Options,
) -> Result<()> {
    let mut agent = SetUserAgentOverrideParams::new(user_agent(device, version));
    agent.accept_language = Some(options.languages.clone());
    agent.user_agent_metadata = Some(metadata(device, version)?);
    page.execute(agent).await?;
    page.execute(SetTimezoneOverrideParams::new(options.timezone.as_str()))
        .await
        .with_context(|| {
            format!(
                "the browser does not know the time zone {}",
                options.timezone
            )
        })?;
    // Without focus, some pages pause their scripts.
    page.execute(SetFocusEmulationEnabledParams::new(true))
        .await?;
    if device == Device::Mobile {
        page.execute(SetDeviceMetricsOverrideParams::new(412, 915, 2.625, true))
            .await?;
        page.execute(SetTouchEmulationEnabledParams::new(true))
            .await?;
    }
    Ok(())
}

pub(super) fn user_agent(device: Device, version: &str) -> String {
    let (platform, mobile) = match device {
        Device::Desktop => ("X11; Linux x86_64", ""),
        Device::Mobile => ("Linux; Android 10; K", " Mobile"),
    };
    format!(
        "Mozilla/5.0 ({platform}) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/{version}.0.0.0{mobile} Safari/537.36"
    )
}

/// The same information in its new form (`Sec-CH-UA`).
fn metadata(device: Device, version: &str) -> Result<UserAgentMetadata> {
    let (platform, platform_version, model) = match device {
        Device::Desktop => ("Linux", "", ""),
        Device::Mobile => ("Android", "10", "K"),
    };
    UserAgentMetadata::builder()
        .platform(platform)
        .platform_version(platform_version)
        .architecture("")
        .model(model)
        .mobile(device == Device::Mobile)
        .brands([
            UserAgentBrandVersion::new("Chromium", version),
            UserAgentBrandVersion::new("Not)A;Brand", "24"),
        ])
        .build()
        .map_err(|error| anyhow!(error))
}

pub(super) async fn show_activity(page: &Page, device: Device) -> Result<()> {
    match device {
        Device::Desktop => {
            for (x, y) in [(200.0, 250.0), (500.0, 400.0), (700.0, 300.0)] {
                mouse(page, DispatchMouseEventType::MouseMoved, x, y, 0.0).await?;
                sleep(Duration::from_millis(30)).await;
            }
            mouse(
                page,
                DispatchMouseEventType::MouseWheel,
                700.0,
                300.0,
                400.0,
            )
            .await?;
        }
        Device::Mobile => swipe(page).await?,
    }
    // The shift key alone has no effect but counts as input.
    for kind in [
        DispatchKeyEventType::RawKeyDown,
        DispatchKeyEventType::KeyUp,
    ] {
        let mut key = DispatchKeyEventParams::new(kind);
        key.key = Some("Shift".to_owned());
        key.code = Some("ShiftLeft".to_owned());
        page.execute(key).await?;
    }
    Ok(())
}

async fn mouse(
    page: &Page,
    kind: DispatchMouseEventType,
    x: f64,
    y: f64,
    wheel: f64,
) -> Result<()> {
    let mut event = DispatchMouseEventParams::new(kind, x, y);
    event.delta_x = Some(0.0);
    event.delta_y = Some(wheel);
    page.execute(event).await?;
    Ok(())
}

/// A real mouse click. Only for the button of a cookie banner!
pub(super) async fn click(page: &Page, x: f64, y: f64) -> Result<()> {
    mouse(page, DispatchMouseEventType::MouseMoved, x, y, 0.0).await?;
    for kind in [
        DispatchMouseEventType::MousePressed,
        DispatchMouseEventType::MouseReleased,
    ] {
        let mut event = DispatchMouseEventParams::new(kind, x, y);
        event.button = Some(MouseButton::Left);
        event.click_count = Some(1);
        page.execute(event).await?;
    }
    Ok(())
}

/// Swipes up. Because of the movement, this does not count as a tap.
async fn swipe(page: &Page) -> Result<()> {
    let at = |y: f64| vec![TouchPoint::new(200.0, y)];
    for (kind, points) in [
        (DispatchTouchEventType::TouchStart, at(700.0)),
        (DispatchTouchEventType::TouchMove, at(500.0)),
        (DispatchTouchEventType::TouchMove, at(300.0)),
        (DispatchTouchEventType::TouchEnd, Vec::new()),
    ] {
        page.execute(DispatchTouchEventParams::new(kind, points))
            .await?;
        sleep(Duration::from_millis(30)).await;
    }
    Ok(())
}
