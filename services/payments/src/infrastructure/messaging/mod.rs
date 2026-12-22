// Kafka consumers for payments service.
// Subscribes to: pod.captured (triggers COD reconciliation), delivery.completed,
//                hub.weight_discrepancy_found (triggers weight surcharge adjustment),
//                pod.pickup.captured (Track A driver ledger debit),
//                order.shipment.cancelled (refunds a captured shipping_fee intent).
pub use logisticos_events::consumer::KafkaConsumer;
pub mod pod_consumer;
pub use pod_consumer::PodConsumer;
pub mod weight_discrepancy_consumer;
pub use weight_discrepancy_consumer::WeightDiscrepancyConsumer;
pub mod pickup_consumer;
pub use pickup_consumer::PickupCapturedConsumer;
pub mod customs_duty_consumer;
pub use customs_duty_consumer::CustomsDutyConsumer;
pub mod shipment_cancelled_consumer;
pub use shipment_cancelled_consumer::ShipmentCancelledConsumer;
pub mod subscription_payment_consumer;
pub use subscription_payment_consumer::SubscriptionPaymentConsumer;
pub mod partner_job_consumer;
pub use partner_job_consumer::PartnerJobConsumer;
#[cfg(test)]
pub(crate) mod test_support;
