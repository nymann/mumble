use anyhow::Result;
use objc2_app_kit::NSWorkspace;

use crate::ports::{ActiveContext, ActiveContextProvider};

pub struct NsWorkspaceContext;

impl NsWorkspaceContext {
    pub fn new() -> Self {
        Self
    }
}

impl ActiveContextProvider for NsWorkspaceContext {
    fn current(&self) -> Result<ActiveContext> {
        // NSWorkspace.shared.frontmostApplication: returns the NSRunningApplication
        // for the app that currently owns the menu bar.
        let ws = unsafe { NSWorkspace::sharedWorkspace() };
        let Some(app) = (unsafe { ws.frontmostApplication() }) else {
            return Ok(ActiveContext::default());
        };
        let bundle_id = unsafe { app.bundleIdentifier() }.map(|s| s.to_string());
        let app_name = unsafe { app.localizedName() }.map(|s| s.to_string());
        Ok(ActiveContext {
            bundle_id,
            app_name,
            project: None,
            effective_mode: None,
        })
    }
}
