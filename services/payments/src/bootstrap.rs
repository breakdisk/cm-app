use std::sync::Arc;
use sqlx::postgres::PgPoolOptions;
use anyhow::Context;
use chrono::Datelike as _;
use crate::config::Config;
use crate::application::services::{
    BillingAggregationService, CodRemittanceService, CodService, InvoiceService,
    MarketplaceSaleService, PaymentIntentService, WalletService, WithdrawalService,
};
use crate::infrastructure::cache::RedisSequenceSource;
use crate::infrastructure::db::{
    PgBillingRunRepository, PgCodRemittanceBatchRepository, PgCodRepository,
    PgInvoiceRepository, PgWalletRepository, PgMerchantBillingAccountRepository,
    PgWithdrawalRequestRepository, PgDriverLedgerRepository, PgPaymentIntentRepository,
};
use crate::infrastructure::external::NetworkInternationalGateway;
use crate::infrastructure::http::OrderIntakeClient;
use crate::api::http::{router, AppState};
use crate::infrastructure::messaging::{PodConsumer, WeightDiscrepancyConsumer, PickupCapturedConsumer, CustomsDutyConsumer, ShipmentCancelledConsumer};
use logisticos_auth::jwt::JwtService;
use logisticos_events::producer::KafkaProducer;

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load().context("Failed to load payments config")?;

    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "payments",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;
    logisticos_auth::partner::log_partner_scope_mode();

    tracing::info!(env = %cfg.app.env, "payments service starting");
    cfg.warn_on_ni_placeholders();

    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO payments, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await
        .context("Failed to connect to PostgreSQL")?;

    logisticos_common::migrations::run(&pool, "payments", &sqlx::migrate!("./migrations")).await
        .context("Payments migration failed")?;

    let kafka = Arc::new(
        KafkaProducer::new(&cfg.kafka.brokers).context("Kafka connection failed")?
    );

    let jwt_secret = std::env::var("AUTH__JWT_SECRET").context("AUTH__JWT_SECRET not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    let invoice_repo     = Arc::new(PgInvoiceRepository::new(pool.clone()));
    let cod_repo         = Arc::new(PgCodRepository::new(pool.clone()));
    let cod_batch_repo   = Arc::new(PgCodRemittanceBatchRepository::new(pool.clone()));
    let wallet_repo      = Arc::new(PgWalletRepository::new(pool.clone()));
    let withdrawal_repo  = Arc::new(PgWithdrawalRequestRepository::new(pool.clone()));
    let billing_run_repo = Arc::new(PgBillingRunRepository::new(pool.clone()));
    let merchant_billing_account_repo = Arc::new(
        PgMerchantBillingAccountRepository::new(pool.clone())
    );
    let sequence_source  = Arc::new(
        RedisSequenceSource::new(&cfg.redis.url).context("Failed to connect to Redis for sequences")?
    );
    let order_intake_client = Arc::new(OrderIntakeClient::new(&cfg.order_intake.url));

    let driver_ledger_repo = Arc::new(PgDriverLedgerRepository::new(pool.clone()));

    let partner_bonus_repo = Arc::new(
        crate::infrastructure::db::partner_bonus_repo::PgPartnerBonusRepo::new(pool.clone())
    );
    let commission_query = Arc::new(
        crate::application::queries::CommissionBreakdownQuery::new(pool.clone())
    );

    let invoice_service = Arc::new(InvoiceService::new(
        Arc::clone(&invoice_repo) as _,
        Arc::clone(&kafka),
        sequence_source as _,
        Arc::clone(&order_intake_client) as _,
    ));
    let cod_service = Arc::new(CodService::new(
        Arc::clone(&cod_repo) as _,
        Arc::clone(&order_intake_client) as _,
        Arc::clone(&kafka),
    ));
    let cod_remittance_service = Arc::new(CodRemittanceService::new(
        Arc::clone(&cod_repo) as _,
        Arc::clone(&cod_batch_repo) as _,
        Arc::clone(&kafka),
        Arc::clone(&merchant_billing_account_repo) as _,
    ));
    let wallet_service = Arc::new(WalletService::new(
        Arc::clone(&wallet_repo) as _,
    ));
    let withdrawal_service = Arc::new(WithdrawalService::new(
        Arc::clone(&wallet_repo) as _,
        Arc::clone(&withdrawal_repo),
        Arc::clone(&kafka),
    ));
    let billing_service = Arc::new(BillingAggregationService::new(
        Arc::clone(&billing_run_repo) as _,
        Arc::clone(&order_intake_client) as _,
        Arc::clone(&invoice_service),
    ));
    // Online card payment (Network International) — optional capability.
    // Absent config must disable *only* this: the internal intents route,
    // the public webhook route, the two payment sweeps, and the
    // shipment.cancelled refund consumer. Every other payments capability
    // (invoicing, COD, wallets, driver ledger, billing) is unaffected and
    // must still boot. Constructed together so a caller can never observe
    // `payment_intent_service: Some(..)` backed by a gateway that failed to
    // build, or vice versa.
    let payment_intent_service: Option<Arc<PaymentIntentService>> = match &cfg.network_international {
        Some(ni_cfg) => {
            tracing::info!("Network International configured — online card payment ENABLED");
            let payment_intent_repo = Arc::new(PgPaymentIntentRepository::new(pool.clone()));
            let ni_gateway = Arc::new(NetworkInternationalGateway::new(ni_cfg.clone()));
            Some(Arc::new(PaymentIntentService::new(
                payment_intent_repo as _,
                ni_gateway as _,
                Arc::clone(&kafka),
            )))
        }
        None => {
            tracing::warn!(
                "NETWORK_INTERNATIONAL__API_KEY and NETWORK_INTERNATIONAL__OUTLET_REF \
                 not set — online card payment is DISABLED (POST /v1/internal/payments/intents, \
                 POST /v1/internal/payments/intents/:id/capture, \
                 POST /v1/internal/payments/intents/:id/void, and \
                 POST /v1/payments/webhooks/network-international will return 503, the \
                 payment-intent sweeps and the shipment.cancelled refund consumer will not run); \
                 invoicing, COD, wallets, driver ledger, and billing are unaffected"
            );
            None
        }
    };

    // SaaS subscription billing. The service itself always exists -- the plan
    // catalogue and the current-plan read work with no gateway -- and only
    // `checkout` needs `payment_intent_service`, answering 503 without it.
    //
    // The identity client is separately optional. Without it a subscription can
    // still be sold and recorded and `tier_synced_at` stays NULL, so the
    // unpaid-for entitlement is a visible work list rather than a payment that
    // silently bought nothing.
    let tier_sync: Option<Arc<dyn crate::infrastructure::external::identity_client::TenantTierSync>> =
        if cfg.identity.url.is_empty() || cfg.identity.internal_secret.is_empty() {
            tracing::warn!(
                "IDENTITY__URL / IDENTITY__INTERNAL_SECRET not set — a subscription payment \
                 will be recorded but the tenant's tier will NOT be granted; \
                 payments.subscriptions.tier_synced_at stays NULL for every one of them"
            );
            None
        } else {
            Some(Arc::new(crate::infrastructure::external::identity_client::IdentityClient::new(
                cfg.identity.url.clone(),
                cfg.identity.internal_secret.clone(),
            )))
        };

    let subscription_service = Arc::new(
        crate::application::services::SubscriptionService::new(
            Arc::new(crate::infrastructure::db::PgSubscriptionRepository::new(pool.clone())) as _,
            payment_intent_service.clone(),
            tier_sync,
            Arc::clone(&kafka),
            cfg.subscription.return_url_base.clone(),
        ),
    );

    let templates_dir = std::env::var("PAYMENTS_TEMPLATES_DIR")
        .unwrap_or_else(|_| "./templates".into());
    let pdf_renderer = match crate::application::services::PdfRenderer::new(&templates_dir).await {
        Ok(r) => {
            tracing::info!("PDF renderer initialised");
            Some(Arc::new(r))
        }
        Err(e) => {
            tracing::warn!(err = %e, "PDF renderer failed to initialise — /invoices/:id/pdf will return 503");
            None
        }
    };

    let state = Arc::new(AppState {
        invoice_service:                   Arc::clone(&invoice_service),
        cod_service:                       Arc::clone(&cod_service),
        cod_remittance_service:            Arc::clone(&cod_remittance_service),
        wallet_service,
        billing_service:                   Arc::clone(&billing_service),
        jwt:                               Arc::clone(&jwt),
        merchant_billing_account_repo:     Arc::clone(&merchant_billing_account_repo) as _,
        commission_query:                  Arc::clone(&commission_query),
        partner_bonus_repo:                Arc::clone(&partner_bonus_repo),
        withdrawal_service,
        pdf_renderer,
        driver_ledger_repo:                Arc::clone(&driver_ledger_repo) as _,
        driver_cash:                       Arc::new(crate::infrastructure::db::PgDriverCashRepository::new(pool.clone())),
        payment_intent_service:            payment_intent_service.clone(),
        subscription_service:              Arc::clone(&subscription_service),
    });

    // What partners are owed for card sales, written when the job is done.
    let marketplace_ledger = crate::infrastructure::db::MarketplaceLedgerRepo::new(pool.clone());
    let marketplace_sales = Arc::new(MarketplaceSaleService::new(
        Arc::new(PgPaymentIntentRepository::new(pool.clone())) as _,
        payment_intent_service.clone(),
        Arc::clone(&order_intake_client) as _,
        marketplace_ledger.clone(),
        Arc::clone(&invoice_service),
    ));

    // Captured subscription payments -> a paid period and a granted tier.
    // Without this a tenant pays for a plan and nothing happens: the intent
    // records a capture, the subscription stays `pending_payment`, and the
    // tier never moves. Constructed inside the spawn so a Kafka hiccup at
    // startup degrades this one consumer rather than the whole service.
    {
        let svc = Arc::clone(&subscription_service);
        let brokers = cfg.kafka.brokers.clone();
        let group_id = cfg.kafka.group_id.clone();
        tokio::spawn(async move {
            match crate::infrastructure::messaging::SubscriptionPaymentConsumer::new(
                &brokers, &group_id, svc,
            ) {
                Ok(consumer) => consumer.run().await,
                Err(e) => tracing::error!("SubscriptionPaymentConsumer could not start: {e}"),
            }
        });
    }

    // Renewal notices, the grace window, and expiry. Also the tier-sync retry:
    // a subscription whose payment was captured while identity was unreachable
    // is a tenant who has paid and been given nothing, and nothing else in the
    // system would ever notice.
    {
        let svc = Arc::clone(&subscription_service);
        tokio::spawn(async move {
            // Hourly. The finest granularity anything here needs is a day
            // (notice window, grace window), so a tighter interval would only
            // re-read the same rows.
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                match svc.sweep().await {
                    Ok(n) if n > 0 => tracing::info!(changed = n, "subscription sweep"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(err = %e, "subscription sweep failed"),
                }
                match svc.sweep_tier_sync().await {
                    Ok(n) if n > 0 => tracing::warn!(
                        recovered = n,
                        "granted tiers that had been paid for but not delivered"
                    ),
                    Ok(_) => {}
                    Err(e) => tracing::error!(err = %e, "tier-sync sweep failed"),
                }
            }
        });
    }

    // Overdue sweep: issued -> overdue once past due, then one
    // `invoice.overdue` event per whole day overdue (feeds business-logic's
    // PaymentOverdue rule). Nothing else ever moved an invoice to overdue.
    {
        let sweep = crate::application::services::OverdueSweep::new(
            Arc::clone(&invoice_repo) as _,
            Arc::new(crate::application::services::overdue_sweep::KafkaOverdueNotifier(Arc::clone(&kafka))),
        );
        // `interval` panics on a zero period; treat 0 as the smallest legal value.
        let secs = cfg.payments.overdue_sweep_secs.max(1);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(secs));
            loop {
                tick.tick().await;
                match sweep.run_once(chrono::Utc::now()).await {
                    Ok(o) if o.moved_to_overdue > 0 || o.notified > 0 || o.publish_failed > 0 => {
                        tracing::info!(
                            moved = o.moved_to_overdue, notified = o.notified,
                            publish_failed = o.publish_failed, "overdue sweep"
                        );
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(err = %e, "overdue sweep failed"),
                }
            }
        });
    }
    // Neighborhood store earnings and settlements: their own routes and state.
    let partner_ledger = crate::infrastructure::db::PartnerLedgerRepo::new(pool.clone());
    let app = router(state)
        .merge(crate::api::http::partner_ledger::router(
            partner_ledger.clone(),
            Arc::clone(&jwt),
        ))
        .merge(crate::api::http::card_sales::router(marketplace_ledger, Arc::clone(&jwt)));

    // Fees a store earns from dispatch's job events. Constructed inside the
    // spawn — see the PodConsumer comment below for why.
    {
        let brokers = cfg.kafka.brokers.clone();
        let group_id = cfg.kafka.group_id.clone();
        tokio::spawn(async move {
            match crate::infrastructure::messaging::PartnerJobConsumer::new(&brokers, &group_id, partner_ledger) {
                Ok(consumer) => consumer.run().await,
                Err(e) => tracing::error!("PartnerJobConsumer could not start: {e}"),
            }
        });
    }

    // Monthly merchant billing cron — runs on the 1st of each month and issues
    // shipment-charges invoices for every (tenant, merchant) pair configured in
    // BILLING_MERCHANT_CONFIG (JSON array of billing merchant descriptors).
    // If the env var is absent or empty, the cron skips with a warning.
    //
    // Each entry must have: tenant_id, merchant_id, tenant_code, merchant_email (optional).
    // Example: '[{"tenant_id":"...","merchant_id":"...","tenant_code":"PH1","merchant_email":"ops@example.com"}]'
    //
    // Billing is idempotent: re-running for the same (tenant, merchant, period) is a no-op.
    let billing_svc_for_cron = Arc::clone(&billing_service);
    tokio::spawn(async move {
        // Check every 6 hours so we don't miss the 1st of the month by more than a few hours.
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(6 * 3_600));
        let mut last_run_month: Option<(i32, u32)> = None;
        loop {
            tick.tick().await;
            let now = chrono::Utc::now();
            let (year, month, day) = (now.year(), now.month(), now.day());
            // Run on the 1st of each month, once per calendar month.
            if day != 1 { continue; }
            if last_run_month == Some((year, month)) { continue; }

            let merchants_json = std::env::var("BILLING_MERCHANT_CONFIG").unwrap_or_default();
            if merchants_json.trim().is_empty() {
                tracing::warn!("Monthly billing cron: BILLING_MERCHANT_CONFIG not set — skipping");
                last_run_month = Some((year, month));
                continue;
            }

            let merchants: Vec<serde_json::Value> = match serde_json::from_str(&merchants_json) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(err = %e, "Monthly billing cron: failed to parse BILLING_MERCHANT_CONFIG");
                    last_run_month = Some((year, month));
                    continue;
                }
            };

            // Bill for the previous calendar month (the one that just ended).
            let (bill_year, bill_month) = if month == 1 { (year - 1, 12u32) } else { (year, month - 1) };
            tracing::info!(
                merchants  = merchants.len(),
                bill_year  = bill_year,
                bill_month = bill_month,
                "Monthly billing cron: starting run",
            );

            for m in &merchants {
                let Some(tenant_id) = m["tenant_id"].as_str().and_then(|s| s.parse::<uuid::Uuid>().ok()) else { continue; };
                let Some(merchant_id) = m["merchant_id"].as_str().and_then(|s| s.parse::<uuid::Uuid>().ok()) else { continue; };
                let tenant_code = m["tenant_code"].as_str().unwrap_or("PH1").to_owned();
                let merchant_email = m["merchant_email"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);

                use crate::application::commands::RunBillingCommand;
                let cmd = RunBillingCommand {
                    tenant_id,
                    tenant_code,
                    merchant_id,
                    merchant_email,
                    year: bill_year,
                    month: bill_month,
                };
                if let Err(e) = billing_svc_for_cron.run_monthly(cmd).await {
                    tracing::error!(
                        err         = %e,
                        tenant_id   = %tenant_id,
                        merchant_id = %merchant_id,
                        "Monthly billing cron: failed for merchant",
                    );
                } else {
                    tracing::info!(
                        tenant_id   = %tenant_id,
                        merchant_id = %merchant_id,
                        "Monthly billing cron: invoice issued",
                    );
                }
            }
            last_run_month = Some((year, month));
        }
    });

    // Nightly COD auto-batching — groups all collected-but-unbatched COD by
    // (tenant, merchant) up to previous UTC midnight and creates remittance batches.
    // Finance can then confirm each batch via HTTP to trigger wallet credit.
    let remittance_svc_for_cron = Arc::clone(&cod_remittance_service);
    tokio::spawn(async move {
        // Run immediately on startup to catch any missed batch, then every 24 hours.
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(24 * 3_600));
        loop {
            tick.tick().await;
            // Cutoff = start of today UTC (i.e. everything collected before today)
            let cutoff = {
                use chrono::{TimeZone, Utc, NaiveTime};
                Utc.from_utc_datetime(
                    &chrono::Utc::now().date_naive().and_time(NaiveTime::MIN)
                )
            };
            if let Err(e) = remittance_svc_for_cron.run_daily_batching(cutoff).await {
                tracing::error!(err = %e, "COD daily batching cron failed");
            }
        }
    });

    // Payment-intent expiry sweep — every 5 minutes, expire any `created`/
    // `pending` intent past its TTL. Publishes payment.intent.failed so
    // order-intake's consumer cancels the shipment the same way a declined
    // card would. Deliberately more frequent than the 30-minute TTL itself so
    // a customer never waits much longer than the TTL to see the cancellation.
    // Only spawned when Network International is configured — with no
    // gateway there can be no intents to expire.
    if let Some(svc) = payment_intent_service.clone() {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5 * 60));
            loop {
                tick.tick().await;
                match svc.sweep_expired().await {
                    Ok(count) if count > 0 => tracing::info!(count, "Payment intent sweep: expired stale intents"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(err = %e, "Payment intent sweep failed"),
                }
            }
        });
    }

    // Pending-refund retry sweep — money-safety backstop for Gap 1: a refund
    // `ShipmentCancelledConsumer` durably recorded (via `mark_refund_requested`,
    // written before the gateway call) but never completed — most commonly
    // because the gateway call itself failed, reverting the intent to
    // `Captured` via the atomic claim in `refund()` (see that method's doc
    // comment) rather than leaving it stuck `Refunding`. Same 5-minute
    // cadence as the expiry sweep above; deliberately a separate spawn/tick
    // so one sweep stalling never blocks the other. Same "only when
    // configured" gate as the expiry sweep above.
    if let Some(svc) = payment_intent_service.clone() {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5 * 60));
            loop {
                tick.tick().await;
                match svc.sweep_pending_refunds().await {
                    Ok(count) if count > 0 => tracing::info!(count, "Pending-refund sweep: retried and completed stalled refunds"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(err = %e, "Pending-refund sweep failed"),
                }
            }
        });
    }

    // Spawn Kafka consumer for pod.captured — runs for the lifetime of the
    // process. Constructed INSIDE the spawn, not before it with
    // `.context(...)?`: `KafkaConsumer::new` does `ClientConfig::create()?`
    // and `.subscribe()?`, so if Kafka is briefly unreachable at startup, a
    // failure at this call site propagates out of `run()` and exits the
    // process BEFORE `axum::serve` binds — invoicing, COD, wallets, driver
    // ledger, and every other HTTP endpoint gone because a message broker
    // hiccuped. Matches the ShipmentCancelledConsumer pattern below and
    // order-intake's `start_status_consumer`: log the failure and keep the
    // rest of the service running instead of taking it down.
    let brokers_for_pod = cfg.kafka.brokers.clone();
    let group_for_pod = cfg.kafka.group_id.clone();
    let cod_service_for_pod = Arc::clone(&cod_service);
    let invoice_service_for_pod = Arc::clone(&invoice_service);
    let sales_for_pod = Arc::clone(&marketplace_sales);
    tokio::spawn(async move {
        match PodConsumer::new(
            &brokers_for_pod,
            &group_for_pod,
            cod_service_for_pod,
            invoice_service_for_pod,
            sales_for_pod,
        ) {
            Ok(consumer) => consumer.run().await,
            Err(e) => tracing::error!("PodConsumer could not start: {e}"),
        }
    });

    // Spawn weight-discrepancy consumer — appends surcharge adjustments to
    // issued invoices when hub-ops finds actual weight > declared weight.
    // Constructed inside the spawn — see the PodConsumer comment above for
    // why. `weight_shutdown_tx` stays in this outer scope (it's signalled
    // after `axum::serve` returns, below); only the receiver moves into the
    // spawn, consumed by whichever match arm runs.
    let (weight_shutdown_tx, weight_shutdown_rx) = tokio::sync::watch::channel(false);
    let brokers_for_weight = cfg.kafka.brokers.clone();
    let group_for_weight = cfg.kafka.group_id.clone();
    let invoice_service_for_weight = Arc::clone(&invoice_service);
    let invoice_repo_for_weight = Arc::clone(&invoice_repo) as Arc<dyn crate::domain::repositories::InvoiceRepository>;
    tokio::spawn(async move {
        match WeightDiscrepancyConsumer::new(
            &brokers_for_weight,
            &group_for_weight,
            invoice_service_for_weight,
            invoice_repo_for_weight,
        ) {
            Ok(consumer) => consumer.run(weight_shutdown_rx).await,
            Err(e) => tracing::error!("WeightDiscrepancyConsumer could not start: {e}"),
        }
    });

    // Spawn pickup.captured consumer — debits the driver's cash-flow ledger
    // for Track A (Balikbayan) pickups so finance can see liability before
    // remittance. Constructed inside the spawn — see the PodConsumer comment
    // above for why.
    let brokers_for_pickup = cfg.kafka.brokers.clone();
    let group_for_pickup = cfg.kafka.group_id.clone();
    let driver_ledger_repo_for_pickup = Arc::clone(&driver_ledger_repo) as Arc<dyn crate::domain::repositories::DriverLedgerRepository>;
    let invoice_service_for_pickup = Arc::clone(&invoice_service);
    let sales_for_pickup = Arc::clone(&marketplace_sales);
    tokio::spawn(async move {
        match PickupCapturedConsumer::new(
            &brokers_for_pickup,
            &group_for_pickup,
            driver_ledger_repo_for_pickup,
            invoice_service_for_pickup,
            sales_for_pickup,
        ) {
            Ok(consumer) => consumer.run().await,
            Err(e) => tracing::error!("PickupCapturedConsumer could not start: {e}"),
        }
    });

    // Spawn customs-duty consumer — generates a customs-duty invoice per
    // payer when a container clears customs with duties owed. Constructed
    // inside the spawn — see the PodConsumer comment above for why.
    let (_customs_duty_shutdown_tx, customs_duty_shutdown_rx) = tokio::sync::watch::channel(false);
    let brokers_for_customs = cfg.kafka.brokers.clone();
    let group_for_customs = cfg.kafka.group_id.clone();
    let invoice_service_for_customs = Arc::clone(&invoice_service);
    tokio::spawn(async move {
        match CustomsDutyConsumer::new(
            &brokers_for_customs,
            &group_for_customs,
            invoice_service_for_customs,
        ) {
            Ok(consumer) => consumer.run(customs_duty_shutdown_rx).await,
            Err(e) => tracing::error!("CustomsDutyConsumer could not start: {e}"),
        }
    });

    // Spawn shipment.cancelled consumer — refunds a captured shipping_fee
    // intent when its shipment is cancelled (a shipment never paid online is
    // a no-op). Constructed inside the spawn, like order-intake's own
    // PaymentConsumer (services/order-intake/src/bootstrap.rs) and, now, the
    // four consumers above: a Kafka client that cannot be created at boot
    // must disable this consumer, not stop the HTTP surface from binding —
    // refunds are best-effort follow-up, not on the critical path for the
    // service to come up.
    //
    // Only spawned when Network International is configured: with no
    // gateway there is never a captured online payment to refund, and
    // `payment_intent_service` (which this consumer also needs) is `None`.
    if let Some(intent_svc_for_cancel) = payment_intent_service.clone() {
        let brokers_for_cancel = cfg.kafka.brokers.clone();
        let group_for_cancel = cfg.kafka.group_id.clone();
        let intent_repo_for_cancel = Arc::new(PgPaymentIntentRepository::new(pool.clone()));
        tokio::spawn(async move {
            match ShipmentCancelledConsumer::new(
                &brokers_for_cancel,
                &group_for_cancel,
                intent_repo_for_cancel as Arc<dyn crate::domain::repositories::PaymentIntentRepository>,
                intent_svc_for_cancel,
            ) {
                Ok(consumer) => consumer.run().await,
                Err(e) => tracing::error!("ShipmentCancelledConsumer could not start: {e}"),
            }
        });
    }

    let addr = format!("{}:{}", cfg.app.host, cfg.app.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("Failed to bind to {addr}"))?;

    tracing::info!(addr = %addr, "payments service listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("Payments server error")?;

    weight_shutdown_tx.send(true).ok();

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async { tokio::signal::ctrl_c().await.expect("ctrl_c") };
    #[cfg(unix)]
    let term = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("sigterm").recv().await;
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
