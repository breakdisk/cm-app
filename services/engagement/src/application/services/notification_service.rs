//! NotificationService — processes queued notifications and dispatches them
//! through the correct channel adapter.
//!
//! Triggered by:
//!   a) Direct API call (from business-logic rules engine)
//!   b) Kafka event consumer (reacts to shipment.created, delivery.completed, etc.)

use std::sync::Arc;
use chrono::Utc;
use logisticos_common::mask::mask_text;
use logisticos_errors::{AppError, AppResult};
use crate::{
    domain::entities::{
        notification::{Notification, NotificationPriority, NotificationStatus},
        template::{NotificationChannel, NotificationTemplate},
    },
    infrastructure::channels::{push::Recipient, ChannelAdapter},
};

/// The addresses a marketing message to `recipient` needs a yes for, each. A social
/// id or an app user id is not one a customer says yes for, so it has none.
pub fn consent_addresses(channel: NotificationChannel, recipient: &str) -> Vec<String> {
    match channel {
        NotificationChannel::WhatsApp | NotificationChannel::Sms | NotificationChannel::Email => {
            vec![recipient.to_owned()]
        }
        NotificationChannel::Push => match Recipient::parse(recipient) {
            Ok(Recipient::Contact { phone, email, .. }) => {
                [phone, email].into_iter().filter(|a| !a.is_empty()).collect()
            }
            _ => vec![],
        },
        NotificationChannel::Messenger
        | NotificationChannel::Telegram
        | NotificationChannel::X
        | NotificationChannel::Viber
        | NotificationChannel::WeChat
        | NotificationChannel::Line
        | NotificationChannel::Slack => vec![],
    }
}

pub struct NotificationService {
    whatsapp: Arc<dyn ChannelAdapter>,
    sms:      Arc<dyn ChannelAdapter>,
    email:    Arc<dyn ChannelAdapter>,
    push:     Arc<dyn ChannelAdapter>,
    /// Shared stub adapter for all social/CRM channels (Messenger, Telegram, X,
    /// Viber, WeChat, Line, Slack). Platform-specific connectors will replace this
    /// per-channel once the connector integration layer is built.
    social:   Arc<dyn ChannelAdapter>,
}

impl NotificationService {
    pub fn new(
        whatsapp: Arc<dyn ChannelAdapter>,
        sms:      Arc<dyn ChannelAdapter>,
        email:    Arc<dyn ChannelAdapter>,
        push:     Arc<dyn ChannelAdapter>,
        social:   Arc<dyn ChannelAdapter>,
    ) -> Self {
        Self { whatsapp, sms, email, push, social }
    }

    pub async fn dispatch(&self, notification: &mut Notification) -> AppResult<()> {
        let adapter: &dyn ChannelAdapter = match notification.channel {
            NotificationChannel::WhatsApp => self.whatsapp.as_ref(),
            NotificationChannel::Sms      => self.sms.as_ref(),
            NotificationChannel::Email    => self.email.as_ref(),
            NotificationChannel::Push     => self.push.as_ref(),
            // Social channels route through the shared stub adapter until
            // platform connectors (Meta Graph API, Telegram Bot API, etc.) are wired.
            NotificationChannel::Messenger
            | NotificationChannel::Telegram
            | NotificationChannel::X
            | NotificationChannel::Viber
            | NotificationChannel::WeChat
            | NotificationChannel::Line
            | NotificationChannel::Slack => self.social.as_ref(),
        };

        match adapter.send(&notification.recipient, &notification.rendered_body, notification.subject.as_deref(), notification.extra_data.as_ref()).await {
            Ok(provider_id) => {
                notification.mark_sent(provider_id);
                tracing::info!(
                    notification_id = %notification.id,
                    channel = notification.channel.as_str(),
                    "Notification sent"
                );
            }
            Err(e) => {
                // Providers quote the number back, and this is logged from here on.
                let e = mask_text(&e);
                notification.mark_failed(e.clone());
                tracing::warn!(
                    notification_id = %notification.id,
                    channel = notification.channel.as_str(),
                    error = %e,
                    retry_count = notification.retry_count,
                    "Notification send failed"
                );
                if !notification.can_retry() {
                    return Err(AppError::ExternalService {
                        service: notification.channel.as_str().into(),
                        message: e,
                    });
                }
            }
        }
        Ok(())
    }

    /// Build a Notification from a template + variables.
    pub fn build_from_template(
        template: &NotificationTemplate,
        tenant_id: uuid::Uuid,
        customer_id: uuid::Uuid,
        recipient: String,
        vars: &serde_json::Value,
        priority: NotificationPriority,
    ) -> AppResult<Notification> {
        let rendered_body = template.render(vars)
            .map_err(AppError::Validation)?;

        let rendered_subject = template.render_subject(vars);

        Ok(Notification {
            id: uuid::Uuid::new_v4(),
            tenant_id,
            customer_id,
            channel: template.channel,
            recipient,
            template_id: template.template_id.clone(),
            rendered_body,
            subject: rendered_subject,
            status: NotificationStatus::Queued,
            priority,
            provider_message_id: None,
            error_message: None,
            queued_at: Utc::now(),
            sent_at: None,
            delivered_at: None,
            retry_count: 0,
            extra_data: None,
        })
    }
}
