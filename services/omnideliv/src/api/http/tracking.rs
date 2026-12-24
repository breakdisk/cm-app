//! Screen D's data. Poll rather than stream: after checkout the interesting
//! events are minutes apart, so an SSE connection held open across a delivery
//! costs a socket per in-flight order to save a request every few seconds.

use std::sync::Arc;

use axum::{extract::{Path, State}, http::StatusCode, routing::get, Json, Router};
use logisticos_auth::middleware::AuthClaims;
use serde::Serialize;
use uuid::Uuid;

use crate::api::http::AppState;

#[derive(Debug, Serialize)]
pub struct TimelineEntry {
    pub event_type: String,
    /// The device clock where there was one, so the timeline shows when things
    /// happened rather than when the server heard about them.
    pub at:         chrono::DateTime<chrono::Utc>,
    pub payload:    serde_json::Value,
}

/// One pickup on the way, for the map.
#[derive(Debug, Serialize)]
pub struct StopView {
    pub vendor_name: String,
    pub lat:         f64,
    pub lng:         f64,
    pub picked_up:   bool,
}

/// One restaurant's progress on this order, for the customer's kitchen view.
///
/// Deliberately carries no refusal reason: that is the vendor's private note,
/// and the customer is only told the restaurant refused.
#[derive(Debug, Serialize)]
pub struct KitchenView {
    /// `""` when the vendor lookup failed. The leg still appears — unlike
    /// `stops`, which needs coordinates — because a nameless row is still the
    /// truth about progress and dropping it would hide a refusal.
    pub vendor_name:          String,
    pub status:               &'static str,
    pub accepted_at:          Option<chrono::DateTime<chrono::Utc>>,
    pub ready_in_minutes:     Option<i32>,
    /// `accepted_at + ready_in_minutes`, only while `preparing`.
    pub expected_ready_at:    Option<chrono::DateTime<chrono::Utc>>,
    pub ready_at:             Option<chrono::DateTime<chrono::Utc>>,
    pub goods_subtotal_cents: i64,
}

/// The customer-facing word for a leg's state. Fewer than `LegStatus`: the
/// customer does not care that acceptance and preparation are separate steps.
///
/// `Settled` reads by fulfilment — a dine-in leg was served at the table, a
/// delivery leg was collected by the courier.
fn kitchen_status(
    s: crate::domain::entities::LegStatus,
    f: crate::domain::entities::Fulfilment,
) -> &'static str {
    use crate::domain::entities::{Fulfilment, LegStatus};
    match s {
        LegStatus::Pending => "waiting",
        LegStatus::Accepted | LegStatus::Preparing => "preparing",
        LegStatus::Ready => "ready",
        LegStatus::PickedUp => "collected",
        LegStatus::Served => "served",
        LegStatus::Settled => match f {
            Fulfilment::DineIn => "served",
            Fulfilment::Delivery => "collected",
        },
        LegStatus::Rejected => "refused",
        LegStatus::Failed => "problem",
    }
}

/// The restaurant's promise as a clock time. Only while `preparing`: once it is
/// ready the promise is spent, and a stale "ready by" would read as lateness.
fn expected_ready_at(
    status: &str,
    accepted_at: Option<chrono::DateTime<chrono::Utc>>,
    ready_in_minutes: Option<i32>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if status != "preparing" {
        return None;
    }
    Some(accepted_at? + chrono::Duration::minutes(i64::from(ready_in_minutes?)))
}

#[derive(Debug, Serialize)]
pub struct TrackResponse {
    pub order_id:          Uuid,
    pub status:            String,
    /// The breakdown a receipt needs. Already columns on `omnideliv.orders` —
    /// the list simply never selected them, so a customer could see what they
    /// owed and never what for.
    pub goods_total_cents:  i64,
    pub delivery_fee_cents: i64,
    pub tip_cents:          i64,
    pub grand_total_cents: i64,
    /// `"cod"` or `"online"`. Without it the client cannot tell an order that
    /// is waiting on a courier from one that is waiting on the customer to
    /// finish paying — both read as `status: "placed"`.
    pub payment_method:    String,
    /// `pending` | `authorized` | `captured` | `voided` | `failed`. Always
    /// `pending` for a COD order, which never touches a gateway.
    pub payment_status:    String,
    /// Taken online. `0` for COD.
    pub prepaid_amount_cents: i64,
    /// What the courier still collects at the door: see `Order::cod_amount_cents`.
    /// Computed here rather than left to the client to subtract, so a partly
    /// prepaid order cannot be rendered as fully paid by a client that never
    /// learned about the split.
    pub cod_amount_cents:  i64,
    /// The hosted-checkout page to send the customer back to, present only
    /// while this order is still payable — see `Order::resumable_checkout_url`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_payment_url: Option<String>,
    pub stops_total:       usize,
    pub stops_collected:   usize,
    pub delivered_at:      Option<chrono::DateTime<chrono::Utc>>,
    pub timeline:          Vec<TimelineEntry>,
    /// `None` unless the order is in motion and the fix is fresh. Never a
    /// last-known point presented as live — a frozen dot a customer believes is
    /// moving is worse than an honest gap.
    pub courier:     Option<crate::application::services::CourierFix>,
    pub eta:         Option<crate::domain::entities::eta::EtaEstimate>,
    /// `None` for orders placed before migration 0013, which carry no
    /// destination. Those degrade to a timeline rather than a guessed point.
    pub destination: Option<crate::domain::entities::eta::LatLng>,
    pub stops:       Vec<StopView>,
    /// One per leg, in `order.legs` order.
    pub kitchen:     Vec<KitchenView>,
}

/// Whether a live courier position may be disclosed for an order in this state.
///
/// Not `placed` or `awaiting_courier` (nobody is carrying it yet), and
/// deliberately not after `delivered` or `cancelled` — a courier's live
/// location must not stay readable from a finished order for the rest of
/// their shift.
fn discloses_position(status: crate::domain::entities::OrderStatus) -> bool {
    use crate::domain::entities::OrderStatus::*;
    matches!(status, Collecting | Delivering)
}

/// The position to actually put on the wire, given the order's state and
/// whatever field-ops last heard.
///
/// Both rules live here rather than inline in the handler so they are testable
/// *together*. Separately they were each correct and the pair was not: the
/// status gate was tested, `is_fresh` was tested, and nothing asserted that a
/// stale fix is dropped — so a courier whose phone died kept a pulsing dot on
/// the customer's screen while the ETA silently disappeared.
fn disclosable_position(
    status: crate::domain::entities::OrderStatus,
    fix: Option<crate::application::services::CourierFix>,
) -> Option<crate::application::services::CourierFix> {
    if !discloses_position(status) {
        return None;
    }
    fix.filter(crate::domain::entities::eta::is_fresh)
}

/// The payload keys a customer may see, per event. An allow-list, because
/// payloads are written for ops: free text, ids and the attempt fee. A new
/// event or key stays private until it is added here.
fn customer_keys(event_type: &str) -> &'static [&'static str] {
    use crate::domain::entities::telemetry::event_type as t;
    match event_type {
        t::LEG_PICKED_UP | t::LEG_SETTLED | t::LEG_FAILED | t::VENDOR_LEG_UNANSWERED => &["vendor_id"],
        t::COURIER_ARRIVED => &["stop_ref"],
        t::PAYMENT_REFUNDED => &["refunded_cents"],
        _ => &[],
    }
}

fn timeline_entry(e: crate::domain::entities::telemetry::TelemetryEvent) -> TimelineEntry {
    let at = e.sla_timestamp();
    let payload: serde_json::Map<String, serde_json::Value> = customer_keys(&e.event_type)
        .iter()
        .filter_map(|k| Some((k.to_string(), e.payload.get(k)?.clone())))
        .collect();
    TimelineEntry {
        at,
        event_type: e.event_type,
        payload: payload.into(),
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/orders", get(my_orders))
        .route("/v1/omnideliv/orders/:id/track", get(track))
}

async fn track(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(order_id): Path<Uuid>,
) -> Result<Json<TrackResponse>, StatusCode> {
    let order = st
        .orders
        .find_by_id(claims.tenant_id, order_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "order lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        // Tenant-scoped in the query, so another tenant's order reads as absent
        // rather than leaking that it exists.
        .ok_or(StatusCode::NOT_FOUND)?;

    // ...and scoped to the customer too. Tenant alone let any signed-in user
    // track any order in the tenant by id — its total, its progress and its
    // whole timeline. NotFound rather than Forbidden, so the response does not
    // confirm the id belongs to a real order.
    if order.customer_id != claims.user_id {
        return Err(StatusCode::NOT_FOUND);
    }

    // A missing timeline is not a missing order. Tracking still answers with
    // the order's state — degrading the detail rather than the whole screen.
    let timeline = st
        .telemetry
        .timeline(claims.tenant_id, order_id)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(err = %e, %order_id, "timeline lookup failed; returning state only");
            Vec::new()
        });

    let stops_collected = order
        .legs
        .iter()
        .filter(|l| l.status == crate::domain::entities::LegStatus::PickedUp)
        .count();

    // Checked before the outbound call, so it is one gate rather than a rule
    // spread across two services, and it saves the call.
    let reported = match (discloses_position(order.status), order.courier_task_id) {
        (true, Some(assignment_id)) => st
            .courier_telemetry
            .position(claims.tenant_id, assignment_id)
            .await
            // A telemetry failure degrades the map and never fails the screen,
            // exactly as a missing timeline degrades rather than 404s above.
            .unwrap_or_else(|e| {
                tracing::error!(err = %e, %order_id, "courier position lookup failed");
                None
            }),
        _ => None,
    };

    // Both rules, applied together. A stale fix is not a position: field-ops
    // answers with the newest row it holds however old that is, so freshness is
    // this layer's to enforce and it must be enforced on the dot, not only on
    // the ETA.
    let courier = disclosable_position(order.status, reported);

    let vendor_ids: Vec<uuid::Uuid> = order.legs.iter().map(|l| l.vendor_id).collect();
    let vendors = st
        .vendors
        .find_by_ids(claims.tenant_id, &vendor_ids)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(err = %e, %order_id, "vendor lookup failed; map will omit stops");
            Vec::new()
        });

    let stops: Vec<StopView> = order
        .legs
        .iter()
        .filter_map(|l| {
            let v = vendors.iter().find(|v| v.id == l.vendor_id)?;
            Some(StopView {
                vendor_name: v.name.clone(),
                lat:         v.lat,
                lng:         v.lng,
                picked_up:   l.status == crate::domain::entities::LegStatus::PickedUp,
            })
        })
        .collect();

    let kitchen: Vec<KitchenView> = order
        .legs
        .iter()
        .map(|l| {
            let status = kitchen_status(l.status, order.fulfilment);
            KitchenView {
                vendor_name: vendors
                    .iter()
                    .find(|v| v.id == l.vendor_id)
                    .map(|v| v.name.clone())
                    .unwrap_or_default(),
                status,
                accepted_at: l.accepted_at,
                ready_in_minutes: l.ready_in_minutes,
                expected_ready_at: expected_ready_at(status, l.accepted_at, l.ready_in_minutes),
                ready_at: l.ready_at,
                goods_subtotal_cents: l.goods_subtotal_cents,
            }
        })
        .collect();

    let destination = match (order.delivery_lat, order.delivery_lng) {
        (Some(lat), Some(lng)) => Some(crate::domain::entities::eta::LatLng { lat, lng }),
        _ => None,
    };

    // Only stops still to collect count towards the remaining journey.
    let remaining: Vec<crate::domain::entities::eta::LatLng> = stops
        .iter()
        .filter(|s| !s.picked_up)
        .map(|s| crate::domain::entities::eta::LatLng { lat: s.lat, lng: s.lng })
        .collect();

    let eta = match (&courier, destination) {
        (Some(fix), Some(dest)) => {
            crate::domain::entities::eta::estimate_eta(fix, &remaining, dest)
        }
        _ => None,
    };

    Ok(Json(TrackResponse {
        order_id:          order.id,
        status:            order.status.as_str().to_string(),
        goods_total_cents:  order.goods_total_cents,
        delivery_fee_cents: order.delivery_fee_cents,
        tip_cents:          order.tip_cents,
        grand_total_cents: order.grand_total_cents,
        payment_method:    order.payment_method.as_str().to_string(),
        payment_status:    order.payment_status.as_str().to_string(),
        prepaid_amount_cents: order.prepaid_amount_cents,
        cod_amount_cents:  order.cod_amount_cents(),
        // Disclosed only to this order's own customer — the `customer_id`
        // check above has already run — and only while the order is still
        // payable.
        resume_payment_url: order.resumable_checkout_url().map(str::to_string),
        stops_total:       order.legs.len(),
        stops_collected,
        delivered_at:      order.delivered_at,
        timeline: timeline.into_iter().map(timeline_entry).collect(),
        courier,
        eta,
        destination,
        stops,
        kitchen,
    }))
}

/// One row of the caller's order list.
#[derive(Debug, serde::Serialize)]
pub struct OrderListItem {
    pub order_id:          uuid::Uuid,
    pub basket_id:         uuid::Uuid,
    pub status:            String,
    /// The breakdown a receipt needs. Already columns on `omnideliv.orders` —
    /// the list simply never selected them, so a customer could see what they
    /// owed and never what for.
    pub goods_total_cents:  i64,
    pub delivery_fee_cents: i64,
    pub tip_cents:          i64,
    pub grand_total_cents: i64,
    /// So the list can distinguish "waiting for a courier" from "you never
    /// finished paying for this" — see `TrackResponse::payment_method`.
    pub payment_method:    String,
    pub payment_status:    String,
    pub prepaid_amount_cents: i64,
    /// `Order::cod_amount_cents`: what is owed at the door.
    pub cod_amount_cents:  i64,
    pub stops_total:       i64,
    pub vendor_names:      String,
    pub placed_at:         chrono::DateTime<chrono::Utc>,
    pub delivered_at:      Option<chrono::DateTime<chrono::Utc>>,
}

/// `GET /v1/omnideliv/orders` — the caller's own orders, newest first.
///
/// Without this an order is unreachable the moment the app is closed: checkout
/// hands you a tracking screen and nothing else ever links back to it. The
/// customer id is taken from the token and never from the query string, so
/// there is no parameter here that could name someone else's history.
async fn my_orders(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<Vec<OrderListItem>>, StatusCode> {
    const LIMIT: i64 = 50;

    let summaries = st
        .orders
        .list_summaries_for_customer(claims.tenant_id, claims.user_id, LIMIT)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "order list failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(
        summaries
            .into_iter()
            .map(|s| OrderListItem {
                order_id:          s.id,
                basket_id:         s.basket_id,
                status:            s.status,
                goods_total_cents:  s.goods_total_cents,
                delivery_fee_cents: s.delivery_fee_cents,
                tip_cents:          s.tip_cents,
                grand_total_cents: s.grand_total_cents,
                payment_method:    s.payment_method,
                payment_status:    s.payment_status,
                prepaid_amount_cents: s.prepaid_amount_cents,
                cod_amount_cents:  s.cod_amount_cents,
                stops_total:       s.stops_total,
                vendor_names:      s.vendor_names,
                placed_at:         s.placed_at,
                delivered_at:      s.delivered_at,
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::OrderStatus::*;

    #[test]
    fn kitchen_status_maps_every_leg_status() {
        use crate::domain::entities::{Fulfilment, LegStatus};
        for s in LegStatus::ALL {
            let delivery = kitchen_status(s, Fulfilment::Delivery);
            let dine_in = kitchen_status(s, Fulfilment::DineIn);
            let (want_delivery, want_dine_in) = match s {
                LegStatus::Pending => ("waiting", "waiting"),
                LegStatus::Accepted | LegStatus::Preparing => ("preparing", "preparing"),
                LegStatus::Ready => ("ready", "ready"),
                LegStatus::PickedUp => ("collected", "collected"),
                LegStatus::Served => ("served", "served"),
                LegStatus::Settled => ("collected", "served"),
                LegStatus::Rejected => ("refused", "refused"),
                LegStatus::Failed => ("problem", "problem"),
            };
            assert_eq!(delivery, want_delivery, "{s:?} delivery");
            assert_eq!(dine_in, want_dine_in, "{s:?} dine-in");
        }
    }

    #[test]
    fn expected_ready_at_is_accept_plus_promise_only_while_preparing() {
        use chrono::TimeZone;
        let t = chrono::Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap();
        let want = chrono::Utc.with_ymd_and_hms(2026, 12, 3, 12, 20, 0).unwrap();
        assert_eq!(expected_ready_at("preparing", Some(t), Some(20)), Some(want));
        assert_eq!(expected_ready_at("ready", Some(t), Some(20)), None);
        assert_eq!(expected_ready_at("preparing", None, Some(20)), None);
        assert_eq!(expected_ready_at("preparing", Some(t), None), None);
    }

    /// A refusal's reason is the vendor's private note; the customer is told
    /// only that the restaurant refused.
    #[test]
    fn a_refused_leg_serialises_no_reason() {
        let v = KitchenView {
            vendor_name: "Lola's".into(),
            status: "refused",
            accepted_at: None,
            ready_in_minutes: None,
            expected_ready_at: None,
            ready_at: None,
            goods_subtotal_cents: 12_000,
        };
        let json = serde_json::to_value(&v).unwrap();
        let obj = json.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![
            "accepted_at", "expected_ready_at", "goods_subtotal_cents",
            "ready_at", "ready_in_minutes", "status", "vendor_name",
        ]);
        assert!(keys.iter().all(|k| !k.contains("reason")));
    }

    fn payload_shown(kind: &str, payload: serde_json::Value) -> serde_json::Value {
        timeline_entry(crate::domain::entities::telemetry::TelemetryEvent::new(
            Uuid::nil(), Uuid::nil(), kind, None, None, payload,
        ))
        .payload
    }

    /// The timeline is the customer's: ops free text, the courier's exception
    /// text and what the courier is paid for a failed attempt stay inside.
    #[test]
    fn the_timeline_never_carries_internal_fields() {
        use crate::domain::entities::telemetry::event_type as t;
        use serde_json::json;
        let internal = json!({
            "reason": "told ops: customer was rude", "by": "ops", "attempt_fee_cents": 2900,
            "exception_id": Uuid::nil(), "intent_id": Uuid::nil(), "assignment_id": Uuid::nil(),
        });
        for kind in [
            t::ORDER_PLACED, t::LEG_PICKED_UP, t::LEG_FAILED, t::LEG_SETTLED,
            t::VENDOR_LEG_UNANSWERED, t::COURIER_CLAIMED, t::COURIER_ARRIVED, t::ORDER_DELIVERED,
            t::ORDER_CANCELLED, t::COURIER_REOFFERED, t::ORDER_ESCALATED, t::PAYMENT_AUTHORIZED,
            t::PAYMENT_CAPTURED, t::PAYMENT_VOIDED, t::EXCEPTION_RAISED, t::EXCEPTION_RETRY,
            t::ORDER_FAILED, t::REFUND_REQUESTED, t::PAYMENT_REFUNDED, "something.new",
        ] {
            assert_eq!(payload_shown(kind, internal.clone()), json!({}), "{kind}");
        }
    }

    #[test]
    fn the_timeline_keeps_the_fields_listed_for_each_event() {
        use crate::domain::entities::telemetry::event_type as t;
        use serde_json::json;
        let all = json!({
            "vendor_id": "v", "stop_ref": "s", "refunded_cents": 100, "reason": "free text",
        });
        assert_eq!(payload_shown(t::LEG_PICKED_UP, all.clone()), json!({ "vendor_id": "v" }));
        assert_eq!(payload_shown(t::COURIER_ARRIVED, all.clone()), json!({ "stop_ref": "s" }));
        assert_eq!(payload_shown(t::PAYMENT_REFUNDED, all.clone()), json!({ "refunded_cents": 100 }));
        assert_eq!(payload_shown("something.new", all), json!({}));
    }

    #[test]
    fn position_is_disclosed_only_while_the_order_is_in_motion() {
        assert!(discloses_position(Collecting));
        assert!(discloses_position(Delivering));
    }

    /// The one that matters: a courier's live location must not remain
    /// readable from an order that is already finished.
    #[test]
    fn a_finished_order_never_discloses_a_position() {
        assert!(!discloses_position(Delivered));
        assert!(!discloses_position(Cancelled));
        assert!(!discloses_position(Failed));
    }

    #[test]
    fn an_order_with_no_courier_yet_discloses_nothing() {
        assert!(!discloses_position(Placed));
        assert!(!discloses_position(AwaitingCourier));
    }

    fn fix(age: i64) -> crate::application::services::CourierFix {
        crate::application::services::CourierFix {
            lat: 14.5995,
            lng: 120.9842,
            heading_deg: None,
            smoothed_speed_kph: Some(20.0),
            age_seconds: age,
        }
    }

    #[test]
    fn a_fresh_fix_on_a_moving_order_is_disclosed() {
        assert!(disclosable_position(Delivering, Some(fix(5))).is_some());
        assert!(disclosable_position(Collecting, Some(fix(5))).is_some());
    }

    /// The bug this function exists for. field-ops answers with the newest row
    /// it holds however old that is, so a courier whose phone died mid-route
    /// keeps reporting one position forever. Showing it is worse than showing
    /// nothing: the customer reads a stationary dot as a courier who has
    /// stopped, not as a signal that was lost.
    #[test]
    fn a_stale_fix_is_dropped_even_while_the_order_is_moving() {
        let stale = crate::domain::entities::eta::FIX_STALE_AFTER_SECS + 1;
        assert!(disclosable_position(Delivering, Some(fix(stale))).is_none());
        assert!(disclosable_position(Collecting, Some(fix(stale))).is_none());
    }

    /// Freshness must not resurrect a position the status gate refused.
    #[test]
    fn a_finished_order_discloses_nothing_however_fresh_the_fix() {
        assert!(disclosable_position(Delivered, Some(fix(0))).is_none());
        assert!(disclosable_position(Cancelled, Some(fix(0))).is_none());
        assert!(disclosable_position(Placed, Some(fix(0))).is_none());
    }

    /// The boundary itself, so the two consumers cannot drift apart: anything
    /// this function keeps, `estimate_eta` must also be willing to price.
    #[test]
    fn the_freshness_boundary_matches_the_one_the_eta_uses() {
        use crate::domain::entities::eta::{estimate_eta, LatLng, FIX_STALE_AFTER_SECS};
        let dest = LatLng { lat: 14.60, lng: 120.99 };

        let at_limit = fix(FIX_STALE_AFTER_SECS);
        assert!(disclosable_position(Delivering, Some(at_limit.clone())).is_some());
        assert!(estimate_eta(&at_limit, &[], dest).is_some());

        let past = fix(FIX_STALE_AFTER_SECS + 1);
        assert!(disclosable_position(Delivering, Some(past.clone())).is_none());
        assert!(estimate_eta(&past, &[], dest).is_none());
    }
}
