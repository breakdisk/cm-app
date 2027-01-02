//! Kafka event consumer for the Engagement Engine.
//!
//! Listens to logistics events and triggers the appropriate notification.
//! This is the core of the automated communication system.
//!
//! Event → Template mapping:
//!   shipment.created        → "shipment_confirmation"   → WhatsApp + Email
//!   driver.assigned         → "pickup_scheduled"        → WhatsApp
//!   driver.pickup.completed → "shipment_picked_up"      → WhatsApp
//!   driver.delivery.completed → "delivery_confirmed"    → WhatsApp + Email
//!   driver.delivery.failed  → "delivery_failed_reschedule" → WhatsApp + SMS
//!   payments.cod.collected  → "cod_receipt"             → WhatsApp
//!   payments.invoice.generated → "invoice_issued"        → Email                    (recipient_type=merchant)
//!   payments.invoice.generated → "payment_receipt"      → WhatsApp + Email + Push  (recipient_type=customer)
//!   payments.cod.remitted      → "cod_remitted"          → Email                    (merchant wallet credited)
//!   payments.wallet.withdrawal_disbursed → "withdrawal_disbursed" → Email + Push    (carrier payout sent)
//!   payments.wallet.withdrawal_rejected  → "withdrawal_rejected"  → Email + Push    (carrier payout declined)
//!   tracking.receipt.email.requested → "shipment_confirmation" → Email   (customer-initiated re-send)
//!   identity.tenant.finalized        → "merchant_welcome"      → Email              (new merchant onboarded)
//!   identity.otp_requested (email)   → "otp_code"             → Email
//!   identity.otp_requested (phone)   → "otp_code"             → SMS
//!   omnideliv.vendor.leg.received    → "vendor_order_received" → WhatsApp + SMS     (the store, verified phone only)

use tracing::{error, info, warn};
use crate::application::services::notification_service::NotificationService;
use crate::domain::entities::notification::NotificationPriority;
use crate::infrastructure::cache::{Suppression, SuppressionCache};
use crate::infrastructure::db::consent::ConsentDb;
use crate::infrastructure::db::NotificationDb;
use crate::application::services::vendor_alert::{alert_id, VendorAlert};
use crate::domain::entities::notification::NotificationStatus;
use logisticos_common::mask::mask_contact;
use logisticos_events::topics;

/// Minimal Kafka publisher interface used by the engagement service to emit
/// `CAMPAIGN_COMPLETED` after fan-out finishes.
#[async_trait::async_trait]
pub trait EngagementPublisher: Send + Sync {
    async fn publish(&self, topic: &str, key: &str, payload: &[u8]) -> anyhow::Result<()>;
}

/// Maps a Kafka event type to the template ID and channel priority.
struct EventNotificationMapping {
    template_id: &'static str,
    priority: NotificationPriority,
    channels: &'static [&'static str],
}

fn get_mapping(event_type: &str) -> Option<EventNotificationMapping> {
    match event_type {
        // Push only, deliberately. The generic branch below resolves the
        // recipient from `customer_id`, and an OmniDeliv order carries no phone
        // or email — so listing whatsapp here would queue a message with an
        // empty destination that silently never arrives. Add channels when
        // contact details are resolved through the CDP, not before.
        topics::OMNIDELIV_ORDER_PLACED => Some(EventNotificationMapping {
            template_id: "omnideliv_order_placed",
            priority: NotificationPriority::Normal,
            channels: &["push"],
        }),
        // High: this is the one the customer is waiting on, and it is also the
        // receipt for money already taken.
        topics::OMNIDELIV_ORDER_DELIVERED => Some(EventNotificationMapping {
            template_id: "omnideliv_order_delivered",
            priority: NotificationPriority::High,
            channels: &["push"],
        }),
        // The three ways an OmniDeliv order ends without arriving. Push only,
        // for the same reason as `placed` above. High: each is about money the
        // customer has already paid.
        topics::OMNIDELIV_ORDER_CANCELLED => Some(EventNotificationMapping {
            template_id: "omnideliv_order_cancelled",
            priority: NotificationPriority::High,
            channels: &["push"],
        }),
        topics::OMNIDELIV_ORDER_FAILED => Some(EventNotificationMapping {
            template_id: "omnideliv_order_failed",
            priority: NotificationPriority::High,
            channels: &["push"],
        }),
        topics::OMNIDELIV_ORDER_REFUNDED => Some(EventNotificationMapping {
            template_id: "omnideliv_order_refunded",
            priority: NotificationPriority::High,
            channels: &["push"],
        }),
        // The one OmniDeliv event addressed to a store rather than a customer.
        // Both channels, not one falling back to the other: an accepted send is
        // not a delivered one (Meta drops free text outside its 24-hour window,
        // and the log adapter accepts everything), so a fallback keyed on the
        // first send's result would never fire.
        topics::OMNIDELIV_VENDOR_LEG_RECEIVED => Some(EventNotificationMapping {
            template_id: "vendor_order_received",
            priority: NotificationPriority::High,
            channels: &["whatsapp", "sms"],
        }),
        topics::SHIPMENT_CREATED => Some(EventNotificationMapping {
            template_id: "shipment_confirmation",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp", "email"],
        }),
        topics::DRIVER_ASSIGNED => Some(EventNotificationMapping {
            template_id: "pickup_scheduled",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp"],
        }),
        topics::PICKUP_COMPLETED => Some(EventNotificationMapping {
            template_id: "shipment_picked_up",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp"],
        }),
        topics::DELIVERY_COMPLETED => Some(EventNotificationMapping {
            template_id: "delivery_confirmed",
            priority: NotificationPriority::High,
            channels: &["whatsapp", "email"],
        }),
        topics::DELIVERY_FAILED => Some(EventNotificationMapping {
            template_id: "delivery_failed_reschedule",
            priority: NotificationPriority::High,
            channels: &["whatsapp", "sms"],
        }),
        topics::COD_COLLECTED => Some(EventNotificationMapping {
            template_id: "cod_receipt",
            priority: NotificationPriority::High,
            channels: &["whatsapp"],
        }),
        topics::COD_REMITTED => Some(EventNotificationMapping {
            template_id: "cod_remitted",
            priority: NotificationPriority::Normal,
            channels: &["email"],
        }),
        topics::WALLET_WITHDRAWAL_DISBURSED => Some(EventNotificationMapping {
            template_id: "withdrawal_disbursed",
            priority: NotificationPriority::High,
            channels: &["email", "push"],
        }),
        topics::WALLET_WITHDRAWAL_REJECTED => Some(EventNotificationMapping {
            template_id: "withdrawal_rejected",
            priority: NotificationPriority::High,
            channels: &["email", "push"],
        }),
        topics::RECEIPT_EMAIL_REQUESTED => Some(EventNotificationMapping {
            template_id: "shipment_confirmation",
            priority: NotificationPriority::Normal,
            channels: &["email"],
        }),
        // CAMPAIGN_TRIGGERED is handled by handle_campaign_triggered() — not routed here.
        // INVOICE_GENERATED channels/template differ by recipient_type.
        // Routing is handled in process_event(); return a placeholder here so
        // the event is not silently dropped by the None arm.
        topics::INVOICE_GENERATED => Some(EventNotificationMapping {
            template_id: "__invoice__",   // sentinel — overridden below
            priority: NotificationPriority::Normal,
            channels: &[],               // sentinel — overridden below
        }),
        // A human operator answered an escalated AI support chat. Push only —
        // the full answer lives in the chat thread the notification opens.
        topics::AGENT_ESCALATION_RESOLVED => Some(EventNotificationMapping {
            template_id: "support_resolution",
            priority:    NotificationPriority::High,
            channels:    &["push"],
        }),
        // Merchant onboarding — send a welcome email when a draft tenant finalizes.
        topics::TENANT_FINALIZED => Some(EventNotificationMapping {
            template_id: "merchant_welcome",
            priority:    NotificationPriority::High,
            channels:    &["email"],
        }),
        // OTP delivery — email or SMS depending on which identifier was provided.
        // Dispatch loop skips whichever recipient field is empty.
        topics::OTP_REQUESTED => Some(EventNotificationMapping {
            template_id: "otp_code",
            priority:    NotificationPriority::High,
            channels:    &["email", "sms"],
        }),
        // Cross-border hub milestones — fanned out per recipient by
        // `handle_hub_milestone`, which synthesises a single-recipient payload and
        // re-enters `process_event` for each shipment in the container.
        topics::CONTAINER_ARRIVED_AT_PORT => Some(EventNotificationMapping {
            template_id: "shipment_at_port",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp", "push"],
        }),
        topics::CONTAINER_CUSTOMS_HOLD => Some(EventNotificationMapping {
            template_id: "shipment_customs_hold",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp", "push"],
        }),
        topics::CONTAINER_CUSTOMS_CLEARED => Some(EventNotificationMapping {
            template_id: "shipment_customs_cleared",
            priority: NotificationPriority::Normal,
            channels: &["whatsapp", "push"],
        }),
        // A completed move lifted the customer a loyalty tier. Push only: it
        // is good news, not something worth an SMS.
        topics::TIER_CHANGED => Some(EventNotificationMapping {
            template_id: "tier_upgraded",
            priority: NotificationPriority::Normal,
            channels: &["push"],
        }),
        // A home-move notice; the template is chosen by its kind below.
        topics::HOME_NOTICE => Some(EventNotificationMapping {
            template_id: "home_notice",
            priority: NotificationPriority::High,
            channels: &["push"],
        }),
        // Truck-marketplace bookings (email only). Fanned out per recipient in
        // `notify_for_event`; see `marketplace_recipients`.
        topics::MARKETPLACE_BOOKING_REQUESTED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_requested",
            priority:    NotificationPriority::Normal,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_ACCEPTED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_accepted",
            priority:    NotificationPriority::Normal,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_REJECTED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_rejected",
            priority:    NotificationPriority::Normal,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_PICKUP_RECORDED => Some(EventNotificationMapping {
            template_id: "marketplace_pickup_recorded",
            priority:    NotificationPriority::Normal,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_DELIVERED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_delivered",
            priority:    NotificationPriority::Normal,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_CANCELLED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_cancelled",
            priority:    NotificationPriority::High,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_DISPUTED => Some(EventNotificationMapping {
            template_id: "marketplace_booking_disputed",
            priority:    NotificationPriority::High,
            channels:    &["email"],
        }),
        topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED => Some(EventNotificationMapping {
            template_id: "marketplace_dispute_resolved",
            priority:    NotificationPriority::High,
            channels:    &["email"],
        }),
        _ => None,
    }
}

fn is_marketplace_event(event_type: &str) -> bool {
    matches!(
        event_type,
        topics::MARKETPLACE_BOOKING_REQUESTED
            | topics::MARKETPLACE_BOOKING_ACCEPTED
            | topics::MARKETPLACE_BOOKING_REJECTED
            | topics::MARKETPLACE_PICKUP_RECORDED
            | topics::MARKETPLACE_BOOKING_DELIVERED
            | topics::MARKETPLACE_BOOKING_CANCELLED
            | topics::MARKETPLACE_BOOKING_DISPUTED
            | topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED
    )
}

fn str_field<'a>(data: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    data[key].as_str().map(str::trim).filter(|v| !v.is_empty())
}

/// Who a marketplace event is emailed to. Empty means "send nothing": the
/// recipient is missing, or the event is one nobody needs telling about.
/// Addresses are trimmed, deduplicated and never empty.
fn marketplace_recipients(event_type: &str, data: &serde_json::Value) -> Vec<String> {
    let merchant = str_field(data, "merchant_email");
    let carrier  = str_field(data, "carrier_email");
    let picked: Vec<Option<&str>> = match event_type {
        topics::MARKETPLACE_BOOKING_REQUESTED | topics::MARKETPLACE_BOOKING_DISPUTED => vec![carrier],
        topics::MARKETPLACE_BOOKING_ACCEPTED
        | topics::MARKETPLACE_BOOKING_REJECTED
        | topics::MARKETPLACE_PICKUP_RECORDED => vec![merchant],
        // A resolved dispute is announced by the dispute_resolved email, and a
        // resolved booking cannot be disputed again, so the "dispute within 48
        // hours" invitation would be false.
        topics::MARKETPLACE_BOOKING_DELIVERED => {
            if data["via_dispute_resolution"].as_bool().unwrap_or(false) { vec![] } else { vec![merchant] }
        }
        // "merchant": they did it themselves. "hold_refused": the merchant got a
        // 409 at booking time and the carrier never saw the request.
        topics::MARKETPLACE_BOOKING_CANCELLED => match data["reason"].as_str() {
            Some("merchant") | Some("hold_refused") => vec![],
            // The carrier had accepted the job, so it is told too.
            Some("operator") => vec![merchant, carrier],
            _ => vec![merchant],
        },
        topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED => vec![merchant, carrier],
        _ => vec![],
    };
    let mut out: Vec<String> = Vec::new();
    for addr in picked.into_iter().flatten() {
        if !out.iter().any(|a| a.eq_ignore_ascii_case(addr)) {
            out.push(addr.to_owned());
        }
    }
    out
}

/// The template for a marketplace event whose wording differs from the topic's
/// mapped one.
fn marketplace_template(event_type: &str, data: &serde_json::Value) -> Option<&'static str> {
    (event_type == topics::MARKETPLACE_BOOKING_CANCELLED && data["reason"].as_str() == Some("operator"))
        .then_some("marketplace_booking_cancelled_by_ops")
}

/// Template variables for a marketplace event, or `None` when the payload lacks
/// something the email's wording needs (the caller skips it with a warning).
fn marketplace_vars(event_type: &str, data: &serde_json::Value) -> Option<serde_json::Value> {
    let booking_id = str_field(data, "booking_id")?;
    let awb = str_field(data, "awb")?;
    let pickup = str_field(data, "pickup_label")?;
    let dropoff = str_field(data, "dropoff_label")?;
    let mut vars = serde_json::json!({
        "booking_id": booking_id,
        "awb": awb,
        "pickup_label": pickup,
        "dropoff_label": dropoff,
    });
    let extra = |vars: &mut serde_json::Value, k: &str, v: &str| { vars[k] = serde_json::Value::from(v); };
    match event_type {
        topics::MARKETPLACE_BOOKING_CANCELLED if str_field(data, "reason") == Some("operator") => {
            extra(&mut vars, "cancel_reason", str_field(data, "reason_text")?);
            let refund = data["refund_due"].as_bool()?;
            extra(&mut vars, "refund_text", if refund { "A refund is due to the merchant." } else { "No refund is due." });
        }
        topics::MARKETPLACE_BOOKING_CANCELLED => {
            let why = match str_field(data, "reason")? {
                "expired" => "the carrier did not answer in time, so the request expired",
                "payment_failed" => "the payment for the booking could not be completed",
                _ => return None,
            };
            extra(&mut vars, "reason_text", why);
        }
        topics::MARKETPLACE_BOOKING_DISPUTED => {
            extra(&mut vars, "reason", str_field(data, "reason")?);
        }
        topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED => {
            let outcome = match str_field(data, "outcome")? {
                "delivered" => "The delivery was upheld and the booking stays completed.",
                "cancelled" => "The booking was cancelled.",
                _ => return None,
            };
            extra(&mut vars, "outcome_text", outcome);
            extra(&mut vars, "resolution_notes", str_field(data, "resolution_notes")?);
            let refund = data["refund_due"].as_bool()?;
            extra(&mut vars, "refund_text", if refund { "A refund is due to the merchant." } else { "No refund is due." });
        }
        _ => {}
    }
    Some(vars)
}

/// Fan-out handler for container milestone events. A container covers many
/// shipments, so these events carry a `details` list of per-shipment recipients.
/// For each recipient we synthesise a single-recipient payload and re-enter
/// `process_event`, reusing the full template/channel/suppression machinery.
pub async fn handle_hub_milestone(
    event_type: &str,
    payload: &serde_json::Value,
    db: &NotificationDb,
    notification_service: &NotificationService,
    suppression_cache: &SuppressionCache,
) {
    let tenant_id = payload["tenant_id"].as_str().unwrap_or_default();
    let data = payload.get("data").unwrap_or(payload);
    let Some(details) = data["details"].as_array() else {
        warn!(event_type, "hub milestone event has no recipient details — no notifications sent");
        return;
    };
    if details.is_empty() {
        warn!(event_type, "hub milestone event has empty details — no notifications sent");
        return;
    }

    for detail in details {
        let synthetic = serde_json::json!({
            "tenant_id": tenant_id,
            "data": {
                "customer_id":     detail["customer_id"].clone(),
                "shipment_id":     detail["shipment_id"].clone(),
                "customer_phone":  detail["customer_phone"].clone(),
                "customer_email":  detail["customer_email"].clone(),
                "customer_name":   detail["customer_name"].clone(),
                "tracking_number": detail["tracking_number"].clone(),
            }
        });
        process_event(event_type, &synthetic, db, notification_service, suppression_cache).await;
    }
}

/// Processes a raw Kafka message payload and triggers the appropriate notification.
/// Called by the Kafka consumer loop in the service bootstrap.
pub async fn process_event(
    event_type: &str,
    payload: &serde_json::Value,
    db: &NotificationDb,
    notification_service: &NotificationService,
    _suppression_cache: &SuppressionCache,
) {
    notify_for_event(event_type, payload, db, notification_service).await;
}

/// [`process_event`] without the suppression cache, which it does not consult
/// (transactional messages are never suppressed) and which cannot be built
/// without a live Redis.
pub async fn notify_for_event(
    event_type: &str,
    payload: &serde_json::Value,
    db: &NotificationDb,
    notification_service: &NotificationService,
) {
    let Some(mapping) = get_mapping(event_type) else {
        // Not every event triggers a notification — this is expected
        return;
    };

    // The event envelope wraps data: { ... }
    let data = payload.get("data").unwrap_or(payload);

    // tenant_id lives at the Event envelope level (payload["tenant_id"]).
    // Some legacy/embedded payloads also embed it inside data. Try envelope first.
    let tenant_id = payload["tenant_id"]
        .as_str()
        .or_else(|| data["tenant_id"].as_str())
        .and_then(|s| s.parse::<uuid::Uuid>().ok());

    let Some(tenant_id) = tenant_id else {
        warn!(event_type, "Event missing tenant_id in envelope and data — skipping notification");
        return;
    };

    // Marketplace bookings: one email per recipient. Validate once, then
    // re-enter with `_recipient` set so each send goes through the common path.
    if is_marketplace_event(event_type) && data.get("_recipient").is_none() {
        let recipients = marketplace_recipients(event_type, data);
        if recipients.is_empty() {
            info!(event_type, "marketplace event has no recipient to email — skipping");
            return;
        }
        if marketplace_vars(event_type, data).is_none() {
            warn!(event_type, "marketplace event missing a field its email needs — skipping");
            return;
        }
        for recipient in recipients {
            let mut data_one = data.clone();
            data_one["_recipient"] = serde_json::Value::from(recipient);
            let synthetic = serde_json::json!({ "tenant_id": tenant_id.to_string(), "data": data_one });
            Box::pin(notify_for_event(event_type, &synthetic, db, notification_service)).await;
        }
        return;
    }

    // Invoice events branch on recipient_type ("merchant" | "customer").
    // All other events address the delivery customer directly.
    let is_invoice_event      = event_type == topics::INVOICE_GENERATED;
    let is_cod_remitted       = event_type == topics::COD_REMITTED;
    let is_withdrawal_event   = event_type == topics::WALLET_WITHDRAWAL_DISBURSED
                             || event_type == topics::WALLET_WITHDRAWAL_REJECTED;
    let is_tenant_finalized   = event_type == topics::TENANT_FINALIZED;
    let is_otp_event          = event_type == topics::OTP_REQUESTED;
    let is_support_resolution = event_type == topics::AGENT_ESCALATION_RESOLVED;
    let is_tier_changed       = event_type == topics::TIER_CHANGED;
    let is_home_notice        = event_type == topics::HOME_NOTICE;

    // A store's own new order. Resolved before anything else so a store that
    // cannot be texted costs one log line and no work.
    let vendor_alert = if event_type == topics::OMNIDELIV_VENDOR_LEG_RECEIVED {
        match VendorAlert::from_payload(data) {
            Ok(alert) => Some(alert),
            Err(reason) => {
                info!(event_type, %reason, vendor_id = data["vendor_id"].as_str().unwrap_or(""),
                      "vendor not texted — the console queue still has the order");
                return;
            }
        }
    } else {
        None
    };

    // For invoice events we resolve (template_id, channels) dynamically here
    // and override the sentinel values from get_mapping().
    let (resolved_template, resolved_channels): (&str, &[&str]) = if is_otp_event || is_withdrawal_event {
        // Template/channels already set correctly in get_mapping(); pass through.
        (mapping.template_id, mapping.channels)
    } else if is_home_notice {
        match home_notice_template(data["kind"].as_str().unwrap_or("")) {
            Some(t) => (t, &["push"]),
            None => {
                warn!(kind = data["kind"].as_str().unwrap_or(""), "HOME_NOTICE of an unknown kind — skipping");
                return;
            }
        }
    } else if is_invoice_event {
        let recipient_type = data["recipient_type"].as_str().unwrap_or("merchant");
        if recipient_type == "customer" {
            ("payment_receipt", &["whatsapp", "email", "push"])
        } else {
            ("invoice_issued", &["email"])
        }
    } else {
        (marketplace_template(event_type, data).unwrap_or(mapping.template_id), mapping.channels)
    };

    let (customer_id, phone, email, vars) = if let Some(alert) = &vendor_alert {
        // Filed under the vendor: `customer_id` is the notification's audit key
        // for whoever it addressed, as it is for a merchant's invoice.
        (alert.vendor_id, alert.phone.clone(), String::new(), alert.vars())
    } else if is_marketplace_event(event_type) {
        let (Some(vars), Some(to), Some(booking_id)) = (
            marketplace_vars(event_type, data),
            str_field(data, "_recipient"),
            str_field(data, "booking_id").and_then(|s| s.parse::<uuid::Uuid>().ok()),
        ) else {
            warn!(event_type, "marketplace event missing booking_id, recipient or a template field — skipping");
            return;
        };
        // The booking is the notification's audit key.
        (booking_id, String::new(), to.to_owned(), vars)
    } else if is_home_notice {
        let Some(account_id) = data["account_id"].as_str().and_then(|s| s.parse::<uuid::Uuid>().ok()) else {
            warn!(event_type, "HOME_NOTICE missing account_id — skipping notification");
            return;
        };
        (account_id, String::new(), String::new(), data["vars"].clone())
    } else if is_tier_changed {
        // `account_id` is the identity user id promotions keys an account
        // by — the same key the push channel looks device tokens up with.
        let Some(account_id) = data["account_id"].as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
        else {
            warn!(event_type, "TIER_CHANGED missing account_id — skipping notification");
            return;
        };
        let vars = serde_json::json!({
            "tier_name": data["tier_name"].as_str().unwrap_or("a new tier"),
            "perk":      data["perk"].as_str().unwrap_or("member benefits"),
            // Opens Offers, where the tier card and the ladder are.
            "deep_link": "logisticos://offers",
        });
        (account_id, String::new(), String::new(), vars)
    } else if is_support_resolution {
        // Escalated AI chat answered by a human. `customer_id` here is the
        // identity user_id of whoever was chatting — the same key the push
        // channel uses for its device-token lookup.
        let Some(customer_id) = data["customer_id"].as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
        else {
            warn!(event_type, "AGENT_ESCALATION_RESOLVED missing customer_id — skipping notification");
            return;
        };

        let vars = serde_json::json!({
            "resolution_notes": data["resolution_notes"].as_str().unwrap_or(""),
            // Opens the Support tab, where the app fetches the full thread.
            "deep_link": format!(
                "logisticos://support/{}",
                data["session_id"].as_str().unwrap_or("")
            ),
        });

        (
            customer_id,
            String::new(),
            data["customer_email"].as_str().unwrap_or("").to_owned(),
            vars,
        )
    } else if is_tenant_finalized {
        // Welcome email to the merchant who just completed onboarding.
        // The event carries owner_email and the finalized business name.
        let owner_email   = data["owner_email"].as_str().unwrap_or("").to_owned();
        let business_name = data["name"].as_str().unwrap_or("Merchant").to_owned();

        if owner_email.is_empty() {
            warn!(event_type, "TENANT_FINALIZED missing owner_email — skipping welcome email");
            return;
        }

        let vars = serde_json::json!({
            "business_name":       business_name,
            "merchant_portal_url": "https://merchant.cargomarket.net",
        });

        // Use tenant_id as the notification audit UUID (no separate customer entity).
        (tenant_id, String::new(), owner_email, vars)
    } else if is_otp_event {
        // OTP delivery — email or SMS based on which identifier was provided.
        // No customer entity exists yet (this fires before otp_verify creates/resolves the user).
        let recipient_email = data["email"].as_str().unwrap_or("").to_owned();
        let phone_number    = data["phone_number"].as_str().unwrap_or("").to_owned();
        let otp_code        = data["otp_code"].as_str().unwrap_or("").to_owned();

        if otp_code.is_empty() || (recipient_email.is_empty() && phone_number.is_empty()) {
            warn!(event_type, "OTP_REQUESTED missing otp_code or both email and phone_number — skipping");
            return;
        }

        let vars = serde_json::json!({ "otp_code": otp_code });
        // Use nil UUID as customer_id — no user record exists at OTP-send time.
        // phone routes to SMS channel; email routes to Email channel.
        // The dispatch loop below skips whichever recipient is empty.
        (uuid::Uuid::nil(), phone_number, recipient_email, vars)
    } else if is_withdrawal_event {
        // Withdrawal disbursed/rejected — notify the carrier partner.
        // carrier_email is stored on the WithdrawalRequest (migration 0013) and forwarded
        // in the event payload. Push fires via tenant_id; email channel gracefully
        // no-ops when carrier_email is empty (carrier did not supply one at request time).
        let amount_cents   = data["amount_centavos"].as_i64().unwrap_or(0);
        let amount_php     = format!("{:.2}", amount_cents as f64 / 100.0);
        let review_note    = data["review_note"].as_str().unwrap_or("").to_owned();
        let withdrawal_id  = data["withdrawal_id"].as_str().unwrap_or("");
        let is_disbursed   = event_type == topics::WALLET_WITHDRAWAL_DISBURSED;

        let carrier_email = data["carrier_email"].as_str().unwrap_or("").to_owned();

        let vars = serde_json::json!({
            "withdrawal_id": withdrawal_id,
            "amount":        amount_php,
            "currency":      "PHP",
            "status":        if is_disbursed { "disbursed" } else { "rejected" },
            "review_note":   review_note,
        });

        // customer_id is tenant_id — sufficient for FCM push lookup.
        // carrier_email is stored on WithdrawalRequest since migration 0013.
        (tenant_id, String::new(), carrier_email, vars)
    } else if is_cod_remitted {
        // COD_REMITTED — notify the merchant that their wallet has been credited.
        // Uses merchant_id as the audit key; phone is empty (email-only).
        let merchant_id = data["merchant_id"].as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .unwrap_or(uuid::Uuid::nil());
        let merchant_email = data["merchant_email"].as_str().unwrap_or("").to_owned();

        let net_cents  = data["net_credit_cents"].as_i64().unwrap_or(0);
        let gross_cents = data["gross_cents"].as_i64().unwrap_or(0);
        let fee_cents  = data["platform_fee_cents"].as_i64().unwrap_or(0);
        let cod_count  = data["cod_count"].as_i64().unwrap_or(0);
        let net_php    = format!("{:.2}", net_cents as f64 / 100.0);
        let gross_php  = format!("{:.2}", gross_cents as f64 / 100.0);
        let fee_php    = format!("{:.2}", fee_cents as f64 / 100.0);

        let vars = serde_json::json!({
            "batch_id":        data["batch_id"].as_str().unwrap_or(""),
            "cod_count":       cod_count,
            "gross_amount":    gross_php,
            "platform_fee":    fee_php,
            "net_credit":      net_php,
            "currency":        "PHP",
            "cutoff_date":     data["cutoff_date"].as_str().unwrap_or(""),
            "remitted_at":     data["remitted_at"].as_str().unwrap_or(""),
        });

        (merchant_id, String::new(), merchant_email, vars)
    } else if is_invoice_event {
        let recipient_type = data["recipient_type"].as_str().unwrap_or("merchant");
        let total_cents = data["total_cents"].as_i64().unwrap_or(0);
        let currency    = data["currency"].as_str().unwrap_or("PHP");
        let total       = format!("{:.2}", total_cents as f64 / 100.0);

        if recipient_type == "customer" {
            // B2C payment receipt — address the customer
            let customer_id = data["customer_id"].as_str()
                .and_then(|s| s.parse::<uuid::Uuid>().ok())
                .unwrap_or(uuid::Uuid::nil());
            let customer_phone = data["customer_phone"].as_str().unwrap_or("").to_owned();
            let customer_email = data["customer_email"].as_str().unwrap_or("").to_owned();

            let vars = serde_json::json!({
                "invoice_id":     data["invoice_id"].as_str().unwrap_or(""),
                "invoice_number": data["invoice_number"].as_str().unwrap_or(""),
                "customer_name":  data["customer_name"].as_str().unwrap_or("Customer"),
                "total_amount":   total,
                "currency":       currency,
                "paid_at":        data["paid_at"].as_str().unwrap_or(""),
                "tracking_number": data["tracking_number"].as_str().unwrap_or(""),
                "deep_link":      format!("logisticos://invoices/{}", data["invoice_id"].as_str().unwrap_or("")),
            });

            (customer_id, customer_phone, customer_email, vars)
        } else {
            // B2B tax invoice — address the merchant
            let merchant_id = data["merchant_id"].as_str()
                .and_then(|s| s.parse::<uuid::Uuid>().ok())
                .unwrap_or(uuid::Uuid::nil());
            let merchant_email = data["merchant_email"].as_str().unwrap_or("").to_owned();

            let vars = serde_json::json!({
                "invoice_id":     data["invoice_id"].as_str().unwrap_or(""),
                "merchant_name":  data["merchant_name"].as_str().unwrap_or("Merchant"),
                "total_amount":   total,
                "currency":       currency,
                "due_date":       data["due_at"].as_str().unwrap_or(""),
                "invoice_number": data["invoice_number"].as_str().unwrap_or(""),
            });

            (merchant_id, String::new(), merchant_email, vars)
        }
    } else {
        let is_receipt_resend = event_type == topics::RECEIPT_EMAIL_REQUESTED;

        // Transactional events may not carry customer_id — TaskCompleted/TaskAssigned
        // only carry contact fields. Fall back to shipment_id as the notification
        // audit key so the message is still delivered to the correct phone/email.
        let customer_id = data["customer_id"].as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .or_else(|| data["shipment_id"].as_str().and_then(|s| s.parse::<uuid::Uuid>().ok()));
        let Some(customer_id) = customer_id else {
            warn!(event_type, "Event missing customer_id and shipment_id — skipping notification");
            return;
        };

        let phone = data["customer_phone"].as_str().unwrap_or("").to_owned();
        let email = if is_receipt_resend {
            data["recipient_email"].as_str().unwrap_or("").to_owned()
        } else {
            data["customer_email"].as_str().unwrap_or("").to_owned()
        };

        // Format fee amounts for receipt display
        let total_fee_cents = data["total_fee_cents"].as_i64().unwrap_or(0);
        // COD_COLLECTED events (CodReconciled payload) use "amount_cents".
        // All other events (TaskCompleted, ShipmentCreated) use "cod_amount_cents".
        let cod_cents = if event_type == topics::COD_COLLECTED {
            data["amount_cents"].as_i64().unwrap_or(0)
        } else {
            data["cod_amount_cents"].as_i64().unwrap_or(0)
        };
        let currency = data["currency"].as_str().unwrap_or("PHP");
        let total_fee = format!("{} {:.2}", currency, total_fee_cents as f64 / 100.0);
        let cod_amount = if cod_cents > 0 {
            format!("{} {:.2}", currency, cod_cents as f64 / 100.0)
        } else {
            "N/A".to_owned()
        };
        let weight_grams = data["weight_grams"].as_u64().unwrap_or(0);
        let weight_display = if weight_grams > 0 {
            format!("{:.1} kg", weight_grams as f64 / 1000.0)
        } else {
            "—".to_owned()
        };

        let vars = serde_json::json!({
            "customer_name":     data["customer_name"].as_str().unwrap_or("Customer"),
            "tracking_number":   data["tracking_number"].as_str().unwrap_or(""),
            "shipment_id":       data["shipment_id"].as_str().unwrap_or(""),
            "driver_name":       data["driver_name"].as_str().unwrap_or(""),
            "estimated_arrival": data["estimated_arrival"].as_str().unwrap_or(""),
            "estimated_delivery": data["estimated_delivery"].as_str().unwrap_or(""),
            "failed_reason":     data["reason"].as_str().unwrap_or(""),
            // OmniDeliv order endings. `refunded_cents` rides only on
            // `order.refunded`; with no currency on the event the wording
            // names no figure rather than printing a bare number.
            "order_id":          data["order_id"].as_str().unwrap_or(""),
            "refund_amount":     omnideliv_refund_amount(data),
            "origin_address":    data["origin_address"].as_str().unwrap_or(""),
            "destination_address": data["destination_address"].as_str().unwrap_or(""),
            "service_type":      data["service_type"].as_str().unwrap_or("standard"),
            "total_fee":         total_fee,
            "cod_amount":        cod_amount,
            "weight":            weight_display,
            "completed_at":      data["completed_at"].as_str().unwrap_or(""),
            "tracking_url":      format!("https://track.logisticos.app/{}", data["tracking_number"].as_str().unwrap_or("")),
        });

        (customer_id, phone, email, vars)
    };

    info!(
        event_type,
        template_id = resolved_template,
        customer_id = %customer_id,
        "Triggering notification"
    );

    use crate::domain::entities::template::{NotificationChannel, NotificationTemplate, TemplatePurpose};

    for channel in resolved_channels {
        let (recipient, notif_channel) = match *channel {
            "whatsapp" => (phone.clone(),  NotificationChannel::WhatsApp),
            "sms"      => (phone.clone(),  NotificationChannel::Sms),
            "email"    => (email.clone(),  NotificationChannel::Email),
            "push"     => (customer_id.to_string(), NotificationChannel::Push),
            _          => continue,
        };

        // Push uses customer_id as the device-token lookup key, so it's always
        // non-empty as long as we have a customer. For other channels, skip if blank.
        if recipient.is_empty() {
            warn!(event_type, channel, "No recipient for channel — skipping");
            continue;
        }

        // The unanswered-leg sweep republishes `leg.received` every minute, so
        // each leg is texted once per channel and the repeats ring the console
        // only. Unknown (the lookup failed) means send: a store told twice is a
        // nuisance, one never told is a lost order.
        let once_id = vendor_alert.as_ref().map(|a| alert_id(a.leg_id, channel));
        if let Some(id) = once_id {
            match db.notification_exists(tenant_id, id).await {
                Ok(true) => {
                    info!(event_type, channel, notification_id = %id, "vendor already texted about this leg");
                    continue;
                }
                Ok(false) => {}
                Err(e) => warn!(event_type, channel, err = %e,
                                "could not check for an earlier vendor alert — sending"),
            }
        }

        // Build inline templates — these are the hardcoded receipt templates.
        // In production, templates come from the DB template registry.
        let (subject, body) = match resolved_template {
            "otp_code" => (
                Some("Your CargoMarket verification code".to_owned()),
                "Your one-time verification code is:\n\n\
                 {{otp_code}}\n\n\
                 This code expires in 5 minutes. Do not share it with anyone.\n\n\
                 — CargoMarket".to_owned(),
            ),
            // OmniDeliv orders that ended without arriving. Inline arms, not DB
            // rows: this consumer never reads `engagement.notification_templates`.
            "omnideliv_order_cancelled" => (
                Some("Your order was cancelled".to_owned()),
                "Your order has been cancelled. If you were charged, the payment is being \
                 returned to your original payment method.".to_owned(),
            ),
            "omnideliv_order_failed" => (
                Some("We couldn't deliver your order".to_owned()),
                "We're sorry — we couldn't complete your delivery. If you paid online, \
                 {{refund_amount}} is being refunded to your original payment method.".to_owned(),
            ),
            "omnideliv_order_refunded" => (
                Some("Your refund is on its way".to_owned()),
                "We've refunded {{refund_amount}} to your original payment method. \
                 It can take a few days to show on your statement.".to_owned(),
            ),
            // Says nothing about the customer or the goods: the event carries
            // neither, and the console is where a store reads what to make.
            // ASCII on purpose — see `vendor_alert`.
            "vendor_order_received" => (
                None,
                "OmniDeliv: new order #{{order_ref}} for {{vendor_name}}. \
                 Open your store console to accept it.".to_owned(),
            ),
            "tier_upgraded" => (
                Some("You're now {{tier_name}}".to_owned()),
                "You've reached {{tier_name}}: {{perk}}. It comes off your moves by itself — no code needed.".to_owned(),
            ),
            "home_waitlist_offered" => (
                Some("A moving team just opened up".to_owned()),
                "{{window}} is yours for {{hold_minutes}} minutes. Open the app to book it before it goes to the next in line.".to_owned(),
            ),
            "home_addendum_pending" => (
                Some("Your survey found more to move".to_owned()),
                "Your crew lead's survey adds {{amount}} to your move. Approve it in the app, or give your crew lead the code {{code}} to approve on their phone. Nothing extra is loaded until you do.".to_owned(),
            ),
            "support_resolution" => (
                Some("Your support request has an answer".to_owned()),
                "A member of our support team has replied to your request:\n\n\
                 {{resolution_notes}}\n\n\
                 Open the app to see the full conversation.\n\n\
                 — CargoMarket Support".to_owned(),
            ),
            "merchant_welcome" => (
                Some("Welcome to CargoMarket, {{business_name}}!".to_owned()),
                "Hi there,\n\n\
                 Your merchant account for {{business_name}} is now active on CargoMarket.\n\n\
                 You can start booking shipments, managing customers, and running campaigns from the \
                 Merchant Portal:\n\
                 {{merchant_portal_url}}\n\n\
                 If you have any questions, our support team is here to help.\n\n\
                 — The CargoMarket Team".to_owned(),
            ),
            "shipment_confirmation" => (
                Some("Shipment Confirmed — {{tracking_number}}".to_owned()),
                "Hi {{customer_name}},\n\n\
                 Your shipment has been confirmed and is being processed.\n\n\
                 Tracking Number: {{tracking_number}}\n\
                 From: {{origin_address}}\n\
                 To:   {{destination_address}}\n\
                 Service: {{service_type}}\n\
                 Weight:  {{weight}}\n\
                 Fee:     {{total_fee}}\n\
                 COD:     {{cod_amount}}\n\n\
                 Track your shipment: {{tracking_url}}\n\n\
                 Thank you for choosing CargoMarket!\n\
                 — CargoMarket Logistics".to_owned(),
            ),
            "pickup_scheduled" => (
                None,
                "Hi {{customer_name}},\n\n\
                 A rider has been assigned to pick up your shipment {{tracking_number}}.\n\
                 Track your pickup: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "shipment_picked_up" => (
                None,
                "Hi {{customer_name}},\n\n\
                 Your package {{tracking_number}} has been picked up and is on its way!\n\
                 Track it here: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "delivery_confirmed" => (
                Some("Delivery Confirmed — {{tracking_number}}".to_owned()),
                "Hi {{customer_name}},\n\n\
                 Your shipment {{tracking_number}} has been delivered!\n\n\
                 Delivered at: {{completed_at}}\n\n\
                 If you have any questions, contact us or track details at: {{tracking_url}}\n\n\
                 Thank you for shipping with CargoMarket!\n\
                 — CargoMarket Logistics".to_owned(),
            ),
            "delivery_failed_reschedule" => (
                None,
                "Hi {{customer_name}},\n\n\
                 We attempted delivery of {{tracking_number}} but couldn't complete it.\n\
                 Reason: {{failed_reason}}\n\n\
                 We'll retry delivery. To reschedule: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "cod_receipt" => (
                None,
                "Hi {{customer_name}},\n\n\
                 Cash on Delivery collected for {{tracking_number}}.\n\
                 Amount: {{cod_amount}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "payment_receipt" => (
                Some("Payment Receipt {{invoice_number}} — CargoMarket".to_owned()),
                "Dear {{customer_name}},\n\n\
                 Your payment has been received and a receipt has been issued.\n\n\
                 Receipt Number: {{invoice_number}}\n\
                 Amount Paid:    {{currency}} {{total_amount}}\n\
                 Date:           {{paid_at}}\n\
                 Tracking:       {{tracking_number}}\n\n\
                 View your receipt in the app: {{deep_link}}\n\n\
                 Thank you for shipping with CargoMarket!\n\
                 — CargoMarket".to_owned(),
            ),
            "invoice_issued" => (
                Some("Invoice {{invoice_number}} — CargoMarket".to_owned()),
                "Dear {{merchant_name}},\n\n\
                 Your invoice {{invoice_number}} has been issued.\n\n\
                 Amount Due: {{currency}} {{total_amount}}\n\
                 Due Date:   {{due_date}}\n\n\
                 You can view and pay your invoice in the CargoMarket Merchant Portal.\n\n\
                 — CargoMarket Billing".to_owned(),
            ),
            "cod_remitted" => (
                Some("COD Remittance — PHP {{net_credit}} credited to your wallet".to_owned()),
                "Dear Merchant,\n\n\
                 Your Cash-on-Delivery remittance has been processed and your wallet has been credited.\n\n\
                 Batch Reference: {{batch_id}}\n\
                 Shipments:       {{cod_count}}\n\
                 Gross COD:       {{currency}} {{gross_amount}}\n\
                 Platform Fee:    {{currency}} {{platform_fee}}\n\
                 Net Credit:      {{currency}} {{net_credit}}\n\
                 Cutoff Date:     {{cutoff_date}}\n\
                 Credited At:     {{remitted_at}}\n\n\
                 You can view your wallet balance and transaction history in the CargoMarket Merchant Portal.\n\n\
                 — CargoMarket Billing".to_owned(),
            ),
            "withdrawal_disbursed" => (
                Some("Withdrawal of PHP {{amount}} Disbursed".to_owned()),
                "Your withdrawal request has been approved and the funds have been transferred.\n\n\
                 Amount:    {{currency}} {{amount}}\n\
                 Reference: {{withdrawal_id}}\n\n\
                 Please allow 1–3 business days for the transfer to appear in your bank account.\n\n\
                 You can view your full payout history in the CargoMarket Partner Portal.\n\n\
                 — CargoMarket Finance".to_owned(),
            ),
            "withdrawal_rejected" => (
                Some("Withdrawal Request Not Approved".to_owned()),
                "Your withdrawal request could not be approved at this time.\n\n\
                 Amount:    {{currency}} {{amount}}\n\
                 Reference: {{withdrawal_id}}\n\
                 Reason:    {{review_note}}\n\n\
                 If you have questions, please contact our partner support team.\n\
                 You can submit a new request from the CargoMarket Partner Portal.\n\n\
                 — CargoMarket Finance".to_owned(),
            ),
            // Truck-marketplace bookings.
            "marketplace_booking_requested" => (
                Some("New truck booking {{awb}} needs your answer".to_owned()),
                "A merchant has requested your truck.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 Open the Partner Portal to accept it with one of your drivers, or decline it. \
                 Requests that go unanswered expire.\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_booking_accepted" => (
                Some("Your truck booking {{awb}} was accepted".to_owned()),
                "Good news — the carrier accepted your truck booking.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 A driver has been assigned and will collect your cargo.\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_booking_rejected" => (
                Some("Your truck booking {{awb}} was declined".to_owned()),
                "The carrier declined your truck booking.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 Any amount held for it is released. You can book another truck from the \
                 Merchant Portal.\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_pickup_recorded" => (
                Some("Cargo for {{awb}} has been collected".to_owned()),
                "Your cargo has been collected and is on its way.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_booking_delivered" => (
                Some("Truck booking {{awb}} delivered".to_owned()),
                "Your truck booking has been delivered.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 If something is wrong, you can raise a dispute within 48 hours of delivery \
                 from the Merchant Portal.\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_booking_cancelled" => (
                Some("Truck booking {{awb}} was cancelled".to_owned()),
                "Your truck booking was cancelled because {{reason_text}}.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_booking_cancelled_by_ops" => (
                Some("Truck booking {{awb}} was cancelled".to_owned()),
                "Our operations team cancelled this truck booking.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 Reason given: {{cancel_reason}}\n\
                 {{refund_text}}\n\n\
                 CargoMarket".to_owned(),
            ),
            "marketplace_booking_disputed" => (
                Some("Dispute raised on truck booking {{awb}}".to_owned()),
                "The merchant has disputed this delivery.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 Reason given: {{reason}}\n\n\
                 Our team will review it and write to you with the outcome.\n\n\
                 — CargoMarket".to_owned(),
            ),
            "marketplace_dispute_resolved" => (
                Some("Dispute on truck booking {{awb}} resolved".to_owned()),
                "The dispute on this truck booking has been resolved.\n\n\
                 Booking: {{awb}}\n\
                 Pickup:  {{pickup_label}}\n\
                 Drop-off: {{dropoff_label}}\n\n\
                 Outcome: {{outcome_text}}\n\
                 {{refund_text}}\n\n\
                 Notes from our team: {{resolution_notes}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "campaign_message" => (
                data.get("subject").and_then(|v| v.as_str()).map(|s| s.to_owned()),
                data.get("body").and_then(|v| v.as_str())
                    .unwrap_or("Hi {{customer_name}}, we have an update for you!")
                    .to_owned(),
            ),
            // ── Cross-border hub milestones (fanned out per recipient) ──
            "shipment_at_port" => (
                Some("Arrived at destination port".to_owned()),
                "Hi {{customer_name}},\n\n\
                 Good news — your shipment {{tracking_number}} has arrived at the destination port and is now awaiting customs processing.\n\n\
                 We'll let you know as soon as it clears. Track it here: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "shipment_customs_hold" => (
                Some("Shipment held at customs".to_owned()),
                "Hi {{customer_name}},\n\n\
                 Your shipment {{tracking_number}} is currently held by customs. This step can take a little longer than usual.\n\n\
                 No action is needed from you right now — we're handling it and will notify you the moment it clears.\n\
                 Track it: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            "shipment_customs_cleared" => (
                Some("Cleared customs — on the way".to_owned()),
                "Hi {{customer_name}},\n\n\
                 Your shipment {{tracking_number}} has cleared customs and is now moving to final delivery.\n\n\
                 Track its journey: {{tracking_url}}\n\n\
                 — CargoMarket".to_owned(),
            ),
            _ => (None, "{{body}}".to_owned()),
        };

        let template = NotificationTemplate {
            id:          uuid::Uuid::new_v4(),
            tenant_id:   Some(tenant_id),
            template_id: resolved_template.to_owned(),
            channel:     notif_channel,
            language:    "en".into(),
            subject,
            body,
            variables:   vars.as_object()
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default(),
            is_active:   true,
            purpose:     TemplatePurpose::Order,
        };

        let mut notification = match NotificationService::build_from_template(
            &template,
            tenant_id,
            customer_id,
            recipient.clone(),
            &vars,
            mapping.priority,
        ) {
            Ok(n) => n,
            Err(e) => {
                error!(event_type, channel, err = %e, "Failed to build notification");
                continue;
            }
        };

        // A push carries its deep link in the payload's data, which is where
        // the app reads it on tap. Until this, only campaigns set it — the
        // invoice-receipt and support-answer pushes named a link in their
        // variables that never reached the phone.
        if *channel == "push" {
            if let Some(link) = vars["deep_link"].as_str().filter(|l| !l.is_empty()) {
                notification.extra_data = Some(serde_json::json!({ "deep_link": link }));
            }
        }

        let outcome = notification_service.dispatch(&mut notification).await;

        // Only a send that worked claims the leg's id. A failed one is filed
        // under its own id, so the next re-alert tries this channel again —
        // which is also the only retry an event-driven send has. The status, not
        // `outcome`: `dispatch` answers Ok for a failure that could be retried.
        if let (Some(id), NotificationStatus::Sent) = (once_id, notification.status) {
            notification.id = id;
        }

        // Persist whatever happened, before reacting to it.
        //
        // Until now only the HTTP `/v1/notifications/send` path wrote a row, so
        // *every* event-driven notification on the platform — shipment created,
        // driver assigned, delivery completed, COD collected — was invisible
        // whether it succeeded or failed. `engagement.notifications` was empty
        // platform-wide while messages were being sent.
        //
        // `dispatch` has already recorded the outcome on the entity
        // (`mark_sent`/`mark_failed`), so one insert captures both cases with
        // the provider id or the error attached. `insert_notification` is
        // ON CONFLICT DO NOTHING, so a Kafka redelivery does not duplicate.
        //
        // A failed insert is logged and does not abort: losing the audit row is
        // worse than nothing, but losing the notification because we could not
        // file it is worse still.
        if let Err(e) = db.insert_notification(&notification).await {
            error!(event_type, channel, err = %e,
                   notification_id = %notification.id, "could not record the notification");
        }

        match outcome {
            Ok(_)  => info!(event_type, channel, recipient = %mask_contact(&recipient), template = resolved_template, "Notification sent"),
            Err(e) => error!(event_type, channel, err = %e, "Notification dispatch failed"),
        }
    }
}

// ---------------------------------------------------------------------------
// Campaign fan-out handler
// ---------------------------------------------------------------------------

/// Handle a `CAMPAIGN_TRIGGERED` event by fanning out to all embedded recipients.
///
/// For each recipient:
///   1. Check suppression (open support ticket) — skip if suppressed.
///   2. Check the company holds a yes to marketing — without one, or if that
///      cannot be read, count the recipient as skipped. Nothing is kept for them.
///   3. Insert a `campaign_sends` row (status = queued).
///   4. Dispatch the notification on the campaign's channel.
///   5. Update the row to sent / failed.
///
/// After all sends, publish `CAMPAIGN_COMPLETED` so the marketing service can
/// flip the campaign status to Completed and record the final counters.
pub async fn handle_campaign_triggered(
    payload:              &serde_json::Value,
    db:                   &NotificationDb,
    consents:             &ConsentDb,
    notification_service: &NotificationService,
    suppression:          &dyn Suppression,
    publisher:            &dyn EngagementPublisher,
) {
    use crate::domain::entities::template::{NotificationChannel, NotificationTemplate, TemplatePurpose};

    // Payload is flat (no data: wrapper) — the marketing service publishes directly.
    let data = payload.get("data").unwrap_or(payload);

    let Some(campaign_id_str) = data["campaign_id"].as_str() else {
        warn!("CAMPAIGN_TRIGGERED missing campaign_id — skipping");
        return;
    };
    let Ok(campaign_id) = campaign_id_str.parse::<uuid::Uuid>() else {
        warn!(campaign_id = campaign_id_str, "CAMPAIGN_TRIGGERED invalid campaign_id UUID");
        return;
    };

    let tenant_id = data["tenant_id"].as_str()
        .or_else(|| payload["tenant_id"].as_str())
        .and_then(|s| s.parse::<uuid::Uuid>().ok());
    let Some(tenant_id) = tenant_id else {
        warn!(campaign_id = %campaign_id, "CAMPAIGN_TRIGGERED missing tenant_id — skipping");
        return;
    };

    // Campaign channel — send only on this channel, not all four.
    let channel_str = match data["channel"].as_str() {
        Some(c) => c,
        None => {
            warn!(campaign_id = %campaign_id, "CAMPAIGN_TRIGGERED missing channel field — skipping");
            return;
        }
    };
    let notif_channel = match channel_str {
        "whatsapp"  => NotificationChannel::WhatsApp,
        "sms"       => NotificationChannel::Sms,
        "email"     => NotificationChannel::Email,
        "push"      => NotificationChannel::Push,
        "messenger" => NotificationChannel::Messenger,
        "telegram"  => NotificationChannel::Telegram,
        "x"         => NotificationChannel::X,
        "viber"     => NotificationChannel::Viber,
        "wechat"    => NotificationChannel::WeChat,
        "line"      => NotificationChannel::Line,
        "slack"     => NotificationChannel::Slack,
        other => {
            warn!(campaign_id = %campaign_id, channel = other, "CAMPAIGN_TRIGGERED unknown channel");
            return;
        }
    };

    // Body / subject resolution — two-tier:
    //   1. Inline: variables.body is set, OR template_id starts with "inline_"
    //      → use variables.body directly (backwards-compat with legacy payloads).
    //   2. Registry: template_id is a valid UUID
    //      → look up engagement.templates; fallback to default string if not found.
    let template_id_str = data["template_id"].as_str().unwrap_or("");
    let inline_body = data["variables"]["body"].as_str()
        .or_else(|| data["body"].as_str());

    let (body, subject) = if inline_body.is_some() || template_id_str.starts_with("inline_") {
        // Inline path — merchant typed the body directly in the campaign builder.
        let b = inline_body
            .unwrap_or("Hi {{customer_name}}, we have an update for you!")
            .to_owned();
        let s = data["subject"].as_str()
            .or_else(|| data["variables"]["subject"].as_str())
            .map(str::to_owned);
        (b, s)
    } else if let Ok(tmpl_uuid) = template_id_str.parse::<uuid::Uuid>() {
        // Registry path — look up the template row from engagement.templates.
        match db.find_template_by_id(tmpl_uuid, tenant_id).await {
            Ok(Some(tmpl)) => {
                info!(
                    campaign_id = %campaign_id,
                    template_id = %tmpl_uuid,
                    "Campaign using registered template"
                );
                (tmpl.body.clone(), tmpl.subject.clone())
            }
            Ok(None) => {
                warn!(
                    campaign_id = %campaign_id,
                    template_id = %tmpl_uuid,
                    "Template not found in registry — using fallback body"
                );
                ("Hi {{customer_name}}, we have an update for you!".to_owned(), None)
            }
            Err(e) => {
                warn!(
                    campaign_id = %campaign_id,
                    template_id = %tmpl_uuid,
                    err = %e,
                    "Template registry lookup failed — using fallback body"
                );
                ("Hi {{customer_name}}, we have an update for you!".to_owned(), None)
            }
        }
    } else {
        // template_id is neither "inline_*" nor a UUID (e.g. a slug) — use fallback.
        warn!(
            campaign_id = %campaign_id,
            template_id = template_id_str,
            "Unrecognised template_id format — using fallback body"
        );
        ("Hi {{customer_name}}, we have an update for you!".to_owned(), None)
    };

    // Optional automation rule context — present when triggered by rules engine.
    let triggered_by_rule_id: Option<uuid::Uuid> = data["triggered_by_rule_id"]
        .as_str()
        .and_then(|s| s.parse().ok());
    let triggered_by_rule_name: Option<String> = data["triggered_by_rule_name"]
        .as_str()
        .map(str::to_owned);

    let Some(recipients) = data["recipients"].as_array() else {
        warn!(campaign_id = %campaign_id, "CAMPAIGN_TRIGGERED has no recipients array — nothing to send");
        return;
    };

    if recipients.is_empty() {
        warn!(campaign_id = %campaign_id, "CAMPAIGN_TRIGGERED recipients list is empty");
        return;
    }

    // Upsert a row into engagement.campaigns before inserting campaign_sends rows.
    // This satisfies the engagement read projection and avoids any residual FK issue.
    let campaign_name = data["name"].as_str().unwrap_or("Campaign");
    let created_by_str = data["created_by"].as_str()
        .and_then(|s| s.parse::<uuid::Uuid>().ok())
        .unwrap_or(uuid::Uuid::nil());
    if let Err(e) = db.upsert_campaign_from_trigger(
        campaign_id,
        tenant_id,
        campaign_name,
        channel_str,
        created_by_str,
        recipients.len() as i64,
    ).await {
        warn!(campaign_id = %campaign_id, err = %e, "Failed to upsert engagement.campaigns row — proceeding with fan-out");
    }

    info!(
        campaign_id = %campaign_id,
        channel = channel_str,
        recipient_count = recipients.len(),
        "Campaign fan-out starting"
    );

    let mut total_sent:   u64 = 0;
    let mut total_failed: u64 = 0;
    let mut total_skipped: u64 = 0;

    for r in recipients {
        let customer_id = r["customer_id"].as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .unwrap_or(uuid::Uuid::nil());

        // Skip if the customer has an open support ticket.
        if customer_id != uuid::Uuid::nil()
            && suppression.is_suppressed(customer_id).await
        {
            info!(
                campaign_id = %campaign_id,
                customer_id = %customer_id,
                "Campaign send suppressed — customer has open support ticket"
            );
            continue;
        }

        // Resolve the channel-specific address.
        let recipient = match channel_str {
            "whatsapp" | "sms" => r["phone"].as_str().unwrap_or("").to_owned(),
            "email"            => r["email"].as_str().unwrap_or("").to_owned(),
            // A campaign addresses a CDP profile, whose id is not the app
            // user's. Its phone and email are the customer's login, so the
            // device is found by those; the profile id is the fallback.
            "push" => crate::infrastructure::channels::push::Recipient::contact(
                tenant_id,
                r["phone"].as_str().unwrap_or(""),
                r["email"].as_str().unwrap_or(""),
            )
            .unwrap_or_else(|| customer_id.to_string()),
            // Social channels use platform_id (Facebook PSID, Telegram chat_id,
            // Slack user_id, etc.). Falls back to customer_id for stub dispatch.
            "messenger" | "telegram" | "x" | "viber" | "wechat" | "line" | "slack" => {
                r["platform_id"].as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| customer_id.to_string())
            }
            _ => continue,
        };

        if recipient.is_empty() && channel_str != "push" {
            warn!(
                campaign_id = %campaign_id,
                channel = channel_str,
                "Recipient missing contact for channel — skipping"
            );
            continue;
        }

        // Before the send row: it is also the customer's inbox copy.
        let (phone, email) = (r["phone"].as_str().unwrap_or(""), r["email"].as_str().unwrap_or(""));
        let yes = match consents.yes_among(tenant_id, &[phone.to_owned(), email.to_owned()]).await {
            Ok(yes) => yes,
            Err(e) => {
                warn!(campaign_id = %campaign_id, customer_id = %customer_id, err = %e, "Campaign send skipped — consent could not be read");
                total_skipped += 1;
                continue;
            }
        };
        let said_yes = |address: &str| yes.iter().any(|y| y == address);
        let permitted = match channel_str {
            "whatsapp" | "sms" | "email" => said_yes(&recipient).then_some(recipient),
            // Only to the devices of an address with a yes.
            "push" => crate::infrastructure::channels::push::Recipient::contact(
                tenant_id,
                if said_yes(phone) { phone } else { "" },
                if said_yes(email) { email } else { "" },
            ),
            // A social id is not one a customer says yes for.
            _ => None,
        };
        let recipient = match permitted {
            Some(recipient) => recipient,
            None => {
                info!(campaign_id = %campaign_id, customer_id = %customer_id, "Campaign send skipped — no yes to marketing");
                total_skipped += 1;
                continue;
            }
        };

        // Persist a campaign_sends row before dispatching.
        let send_id = match db.insert_campaign_send(
            campaign_id,
            customer_id,
            channel_str,
            triggered_by_rule_id,
            triggered_by_rule_name.as_deref(),
        ).await {
            Ok(id) => id,
            Err(e) => {
                error!(campaign_id = %campaign_id, err = %e, "Failed to insert campaign_send row");
                total_failed += 1;
                continue;
            }
        };

        // Build template variables.
        // - {{customer_name}} and {{name}} are always available (fallback "Customer").
        //   Both keys map to the same value so merchants can use either placeholder.
        // - {{phone}} is injected for whatsapp/sms channels when the recipient has a
        //   non-empty phone string, letting templates include the customer's number.
        // The var_names list must match exactly the keys present in vars_map so that
        // render() — which errors on any declared-but-missing variable — stays safe.
        let customer_name = r["name"].as_str().unwrap_or("Customer");
        let mut vars_map = serde_json::json!({
            "customer_name": customer_name,
            "name":          customer_name,
        });
        let mut var_names = vec!["customer_name".to_owned(), "name".to_owned()];

        if channel_str == "whatsapp" || channel_str == "sms" {
            if let Some(phone_str) = r["phone"].as_str().filter(|s| !s.is_empty()) {
                vars_map["phone"] = serde_json::Value::String(phone_str.to_owned());
                var_names.push("phone".to_owned());
            }
        }
        let vars = vars_map;

        let template = NotificationTemplate {
            id:          uuid::Uuid::new_v4(),
            tenant_id:   Some(tenant_id),
            template_id: "campaign_message".to_owned(),
            channel:     notif_channel,
            language:    "en".into(),
            subject:     subject.clone(),
            body:        body.clone(),
            variables:   var_names,
            is_active:   true,
            purpose:     TemplatePurpose::Marketing,
        };

        let mut notification = match NotificationService::build_from_template(
            &template,
            tenant_id,
            customer_id,
            recipient.clone(),
            &vars,
            NotificationPriority::Low,
        ) {
            Ok(n)  => n,
            Err(e) => {
                error!(campaign_id = %campaign_id, err = %e, "Failed to build campaign notification");
                db.update_campaign_send_status(send_id, "failed", None, Some(e.to_string()))
                    .await.ok();
                total_failed += 1;
                continue;
            }
        };

        // The inbox copy, kept whether or not the channel delivers it. Found
        // by the customer id, or by the email/phone it went to — campaign
        // recipients are CDP profiles, not app users.
        {
            use crate::api::http::inbox::{entry_for, normalise_address};
            let (title, inbox_body) = entry_for(
                notification.subject.as_deref(),
                campaign_name,
                &notification.rendered_body,
            );
            let deep_link = data["variables"]["deep_link"].as_str().filter(|s| !s.is_empty());
            // The address the send went to; for push, the phone or email that
            // said yes, so a push campaign reaches the inbox too.
            let address = match channel_str {
                "push" => yes.first().and_then(|a| normalise_address(a)),
                _ => normalise_address(&recipient),
            };
            if let Err(e) = db
                .set_campaign_send_inbox(send_id, tenant_id, &title, &inbox_body, deep_link, address.as_deref())
                .await
            {
                warn!(campaign_id = %campaign_id, err = %e, "Failed to keep the inbox copy — the send goes ahead");
            }
        }

        // For push campaigns, forward any deep_link (or other metadata) from the
        // campaign's template variables so the push adapter can attach it to the
        // Expo notification's `data` field and the customer app can deep-navigate.
        if channel_str == "push" {
            let campaign_vars = &data["variables"];
            if campaign_vars.as_object().is_some_and(|o| !o.is_empty()) {
                notification.extra_data = Some(campaign_vars.clone());
            }
        }

        match notification_service.dispatch(&mut notification).await {
            Ok(_) => {
                db.update_campaign_send_status(
                    send_id,
                    "sent",
                    notification.provider_message_id.clone(),
                    None,
                )
                .await.ok();
                total_sent += 1;
                info!(
                    campaign_id = %campaign_id,
                    channel = channel_str,
                    recipient = %mask_contact(&recipient),
                    "Campaign send dispatched"
                );
            }
            Err(e) => {
                db.update_campaign_send_status(send_id, "failed", None, Some(e.to_string()))
                    .await.ok();
                total_failed += 1;
                error!(
                    campaign_id = %campaign_id,
                    channel = channel_str,
                    err = %e,
                    "Campaign send failed"
                );
            }
        }
    }

    // Count rows that reached 'sent' status as the best available proxy for
    // "delivered" — delivery receipt webhooks would update these later when wired.
    let total_delivered: u64 = db
        .count_campaign_sends_by_status(campaign_id, "sent")
        .await
        .unwrap_or_else(|e| {
            warn!(campaign_id = %campaign_id, err = %e, "Failed to count sent rows — falling back to total_sent for total_delivered");
            total_sent as i64
        }) as u64;

    // Update the engagement-side campaign record to 'completed'.
    db.complete_engagement_campaign(
        campaign_id,
        total_sent as i64,
        total_delivered as i64,
        total_failed as i64,
        total_skipped as i64,
    )
    .await
    .ok();

    info!(
        campaign_id = %campaign_id,
        total_sent,
        total_delivered,
        total_failed,
        total_skipped,
        "Campaign fan-out complete — publishing CAMPAIGN_COMPLETED"
    );

    // Signal the marketing service to flip status → Completed and record counters.
    let completed_payload = serde_json::json!({
        "campaign_id":     campaign_id,
        "tenant_id":       tenant_id,
        "total_sent":      total_sent,
        "total_delivered": total_delivered,
        "total_failed":    total_failed,
        "total_skipped":   total_skipped,
    });
    if let Err(e) = publisher.publish(
        topics::CAMPAIGN_COMPLETED,
        &campaign_id.to_string(),
        &serde_json::to_vec(&completed_payload).unwrap_or_default(),
    ).await {
        error!(campaign_id = %campaign_id, err = %e, "Failed to publish CAMPAIGN_COMPLETED");
    }
}

/// How an OmniDeliv refund is worded: a figure only when the event carries both
/// the amount and its currency, otherwise "the amount you paid" — a full refund
/// is the only policy today, so that is accurate rather than evasive.
fn omnideliv_refund_amount(data: &serde_json::Value) -> String {
    match (data["refunded_cents"].as_i64(), data["currency"].as_str()) {
        (Some(c), Some(cur)) if c > 0 && !cur.is_empty() => format!("{cur} {:.2}", c as f64 / 100.0),
        _ => "the amount you paid".to_owned(),
    }
}

/// The template for a home-move notice's kind. None for a kind this build
/// does not know: dropped with a warning, never sent as something else.
fn home_notice_template(kind: &str) -> Option<&'static str> {
    match kind {
        "waitlist_offered" => Some("home_waitlist_offered"),
        "addendum_pending" => Some("home_addendum_pending"),
        _ => None,
    }
}

#[cfg(test)]
mod omnideliv_ending_tests {
    use super::*;

    /// Each ending is wired to a push template. A missing mapping is a silent
    /// drop: the customer is refunded and never told.
    #[test]
    fn each_omnideliv_ending_has_a_push_mapping() {
        for (topic, template) in [
            (topics::OMNIDELIV_ORDER_CANCELLED, "omnideliv_order_cancelled"),
            (topics::OMNIDELIV_ORDER_FAILED,    "omnideliv_order_failed"),
            (topics::OMNIDELIV_ORDER_REFUNDED,  "omnideliv_order_refunded"),
        ] {
            let m = get_mapping(topic).unwrap_or_else(|| panic!("{topic} has no mapping"));
            assert_eq!(m.template_id, template);
            assert_eq!(m.channels, &["push"], "an OmniDeliv order carries no phone or email");
        }
    }

    #[test]
    fn the_refund_wording_names_a_figure_only_when_it_can_name_the_currency() {
        let with = serde_json::json!({ "refunded_cents": 45_900, "currency": "AED" });
        assert_eq!(omnideliv_refund_amount(&with), "AED 459.00");

        let without = serde_json::json!({ "refunded_cents": 45_900 });
        assert_eq!(omnideliv_refund_amount(&without), "the amount you paid");

        let none = serde_json::json!({});
        assert_eq!(omnideliv_refund_amount(&none), "the amount you paid");
    }
}

#[cfg(test)]
mod vendor_alert_mapping_tests {
    use super::*;

    /// Without a mapping the consumer drops the event silently, which is the
    /// state this topic was in from the day it was first published.
    #[test]
    fn a_new_vendor_leg_goes_to_the_store_by_phone_only() {
        let m = get_mapping(topics::OMNIDELIV_VENDOR_LEG_RECEIVED).expect("mapped");
        assert_eq!(m.template_id, "vendor_order_received");
        assert_eq!(m.channels, &["whatsapp", "sms"]);
    }

    /// Nobody asked to be texted about their own tap.
    #[test]
    fn a_stores_own_answer_is_not_echoed_back_to_it() {
        assert!(get_mapping(topics::OMNIDELIV_VENDOR_LEG_ACCEPTED).is_none());
        assert!(get_mapping(topics::OMNIDELIV_VENDOR_LEG_REJECTED).is_none());
    }
}

#[cfg(test)]
mod home_notice_tests {
    use super::home_notice_template;

    #[test]
    fn each_kind_has_its_message_and_an_unknown_one_none() {
        assert_eq!(home_notice_template("waitlist_offered"), Some("home_waitlist_offered"));
        assert_eq!(home_notice_template("addendum_pending"), Some("home_addendum_pending"));
        assert_eq!(home_notice_template("something_new"), None);
    }
}

#[cfg(test)]
mod marketplace_tests {
    use super::*;
    use serde_json::json;

    const ALL: [&str; 8] = [
        topics::MARKETPLACE_BOOKING_REQUESTED,
        topics::MARKETPLACE_BOOKING_ACCEPTED,
        topics::MARKETPLACE_BOOKING_REJECTED,
        topics::MARKETPLACE_PICKUP_RECORDED,
        topics::MARKETPLACE_BOOKING_DELIVERED,
        topics::MARKETPLACE_BOOKING_CANCELLED,
        topics::MARKETPLACE_BOOKING_DISPUTED,
        topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED,
    ];

    fn base() -> serde_json::Value {
        json!({
            "booking_id": "11111111-1111-1111-1111-111111111111",
            "awb": "CM-PH1-T0000001X",
            "pickup_label": "Cebu",
            "dropoff_label": "Manila",
            "merchant_email": "m@example.com",
            "carrier_email": "c@example.com",
            "reason": "expired",
            "outcome": "delivered",
            "refund_due": false,
            "resolution_notes": "Checked the POD",
        })
    }

    #[test]
    fn each_marketplace_event_maps_to_an_email_template() {
        let expected = [
            "marketplace_booking_requested", "marketplace_booking_accepted",
            "marketplace_booking_rejected", "marketplace_pickup_recorded",
            "marketplace_booking_delivered", "marketplace_booking_cancelled",
            "marketplace_booking_disputed", "marketplace_dispute_resolved",
        ];
        for (topic, tpl) in ALL.iter().zip(expected) {
            let m = get_mapping(topic).unwrap_or_else(|| panic!("no mapping for {topic}"));
            assert_eq!(m.template_id, tpl);
            assert_eq!(m.channels, &["email"]);
        }
    }

    #[test]
    fn a_marketplace_event_without_the_recipient_email_is_skipped() {
        let mut d = base();
        d.as_object_mut().unwrap().remove("merchant_email");
        assert!(marketplace_recipients(topics::MARKETPLACE_BOOKING_ACCEPTED, &d).is_empty());
        assert_eq!(
            marketplace_recipients(topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, &d),
            vec!["c@example.com".to_owned()]
        );
        let full = base();
        assert_eq!(
            marketplace_recipients(topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, &full),
            vec!["m@example.com".to_owned(), "c@example.com".to_owned()]
        );
        assert_eq!(
            marketplace_recipients(topics::MARKETPLACE_BOOKING_REQUESTED, &full),
            vec!["c@example.com".to_owned()]
        );
        let mut by_merchant = base();
        by_merchant["reason"] = json!("merchant");
        assert!(marketplace_recipients(topics::MARKETPLACE_BOOKING_CANCELLED, &by_merchant).is_empty());
        let mut blank = base();
        blank["merchant_email"] = json!("  ");
        assert!(marketplace_recipients(topics::MARKETPLACE_BOOKING_ACCEPTED, &blank).is_empty());
    }

    #[test]
    fn same_address_for_both_parties_is_sent_once() {
        let mut d = base();
        d["carrier_email"] = json!("M@example.com");
        assert_eq!(marketplace_recipients(topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, &d).len(), 1);
    }

    #[test]
    fn hold_refused_cancellation_sends_nothing() {
        let mut d = base();
        d["reason"] = json!("hold_refused");
        assert!(marketplace_recipients(topics::MARKETPLACE_BOOKING_CANCELLED, &d).is_empty());
    }

    #[test]
    fn a_delivery_via_dispute_resolution_sends_nothing() {
        let mut d = base();
        d["via_dispute_resolution"] = json!(true);
        assert!(marketplace_recipients(topics::MARKETPLACE_BOOKING_DELIVERED, &d).is_empty());
        d["via_dispute_resolution"] = json!(false);
        assert_eq!(marketplace_recipients(topics::MARKETPLACE_BOOKING_DELIVERED, &d).len(), 1);
        d.as_object_mut().unwrap().remove("via_dispute_resolution");
        assert_eq!(marketplace_recipients(topics::MARKETPLACE_BOOKING_DELIVERED, &d).len(), 1);
    }

    #[test]
    fn a_payload_missing_a_template_field_yields_no_vars() {
        for topic in ALL {
            assert!(marketplace_vars(topic, &base()).is_some(), "{topic}");
            for key in ["awb", "pickup_label", "dropoff_label", "booking_id"] {
                let mut d = base();
                d.as_object_mut().unwrap().remove(key);
                assert!(marketplace_vars(topic, &d).is_none(), "{topic} without {key}");
            }
        }
        let mut d = base();
        d.as_object_mut().unwrap().remove("resolution_notes");
        assert!(marketplace_vars(topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, &d).is_none());
        let mut d = base();
        d.as_object_mut().unwrap().remove("reason");
        assert!(marketplace_vars(topics::MARKETPLACE_BOOKING_DISPUTED, &d).is_none());
        assert!(marketplace_vars(topics::MARKETPLACE_BOOKING_CANCELLED, &d).is_none());
    }

    fn operator_cancel(refund_due: bool) -> serde_json::Value {
        let mut d = base();
        d["reason"] = json!("operator");
        d["reason_text"] = json!("The truck broke down");
        d["refund_due"] = json!(refund_due);
        d
    }

    #[test]
    fn an_operator_cancel_is_emailed_to_both_parties_and_others_are_not() {
        assert_eq!(
            marketplace_recipients(topics::MARKETPLACE_BOOKING_CANCELLED, &operator_cancel(true)),
            vec!["m@example.com".to_owned(), "c@example.com".to_owned()]
        );
        for reason in ["expired", "payment_failed"] {
            let mut d = base();
            d["reason"] = json!(reason);
            assert_eq!(
                marketplace_recipients(topics::MARKETPLACE_BOOKING_CANCELLED, &d),
                vec!["m@example.com".to_owned()], "{reason}"
            );
        }
    }

    #[test]
    fn an_operator_cancel_has_its_own_template_and_says_who_gets_a_refund() {
        let cancelled = topics::MARKETPLACE_BOOKING_CANCELLED;
        assert_eq!(marketplace_template(cancelled, &operator_cancel(true)), Some("marketplace_booking_cancelled_by_ops"));
        assert_eq!(marketplace_template(cancelled, &base()), None, "other reasons keep the mapped template");

        let vars = marketplace_vars(cancelled, &operator_cancel(true)).unwrap();
        assert_eq!(vars["cancel_reason"], "The truck broke down");
        assert_eq!(vars["refund_text"], "A refund is due to the merchant.");
        let vars = marketplace_vars(cancelled, &operator_cancel(false)).unwrap();
        assert_eq!(vars["refund_text"], "No refund is due.");

        for key in ["reason_text", "refund_due"] {
            let mut d = operator_cancel(true);
            d.as_object_mut().unwrap().remove(key);
            assert!(marketplace_vars(cancelled, &d).is_none(), "without {key}");
        }
    }

    /// User text reaches the email as text: escaped once, by the renderer, and
    /// never read as another placeholder.
    #[test]
    fn user_text_in_a_marketplace_email_is_escaped_exactly_once() {
        use crate::domain::entities::template::{NotificationChannel, NotificationTemplate, TemplatePurpose};
        let evil = r#"<a href="x">click</a> & {{booking_id}}"#;
        let once = "&lt;a href=&quot;x&quot;&gt;click&lt;/a&gt; &amp; {{booking_id}}";
        let mut d = base();
        for key in ["reason", "resolution_notes", "pickup_label", "dropoff_label", "awb"] {
            d[key] = json!(evil);
        }
        let mut ops = d.clone();
        ops["reason"] = json!("operator");
        ops["reason_text"] = json!(evil);
        for (topic, d, keys) in [
            (topics::MARKETPLACE_BOOKING_DISPUTED, &d, ["awb", "pickup_label", "dropoff_label", "reason"]),
            (topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, &d, ["awb", "pickup_label", "dropoff_label", "resolution_notes"]),
            (topics::MARKETPLACE_BOOKING_CANCELLED, &ops, ["awb", "pickup_label", "dropoff_label", "cancel_reason"]),
        ] {
            let vars = marketplace_vars(topic, d).unwrap();
            for key in keys {
                let t = NotificationTemplate {
                    id: uuid::Uuid::new_v4(), tenant_id: None, template_id: "t".into(),
                    channel: NotificationChannel::Email, language: "en".into(),
                    subject: Some(format!("Re {{{{{key}}}}}")),
                    body: format!("Value: {{{{{key}}}}}"),
                    variables: vars.as_object().unwrap().keys().cloned().collect(), is_active: true,
                    purpose: TemplatePurpose::Order,
                };
                assert_eq!(t.render(&vars).unwrap(), format!("Value: {once}"), "{topic} {key}");
                assert_eq!(t.render_subject(&vars).unwrap(), format!("Re {evil}"), "{topic} {key}");
            }
        }
    }
}
