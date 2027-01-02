//! LogChannelAdapter — a no-send adapter that logs at INFO level that there was
//! a notification, never what it said or to whom, and returns a synthetic
//! provider id. Wired in place of a real channel adapter (Twilio, SES, Expo)
//! when that channel's credentials are missing or set to placeholder values.
//!
//! Purpose: during MVP/pre-prod the engagement service still needs to *prove*
//! that events flow end-to-end through the template → dispatch → channel
//! path. Failing the real adapter (401 from Twilio, etc.) would mark the
//! notification failed and muddy the signal. The log adapter succeeds and logs
//! a line, so booking a test shipment on prod is a working verification
//! harness. The body stays out of it: it can hold a sign-in code.

use async_trait::async_trait;
use logisticos_common::mask::mask_contact;
use super::ChannelAdapter;

pub struct LogChannelAdapter {
    channel: &'static str,
}

impl LogChannelAdapter {
    pub fn new(channel: &'static str) -> Self {
        Self { channel }
    }
}

#[async_trait]
impl ChannelAdapter for LogChannelAdapter {
    async fn send(&self, recipient: &str, body: &str, subject: Option<&str>, _data: Option<&serde_json::Value>) -> Result<String, String> {
        tracing::info!(
            channel = self.channel,
            recipient = %mask_contact(recipient),
            subject = subject.unwrap_or(""),
            body_len = body.len(),
            "LogChannelAdapter: would send notification (no credentials configured)",
        );
        Ok(format!("log-{}-{}", self.channel, uuid::Uuid::new_v4()))
    }
}
