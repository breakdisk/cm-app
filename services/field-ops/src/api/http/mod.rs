pub mod cash_handins;
pub mod couriers;
pub mod health;

use std::sync::Arc;
use axum::Router;

use crate::application::services::DispatchService;
use crate::infrastructure::db::PgCashHandinRepository;

pub struct AppState {
    pub dispatch: Arc<DispatchService>,
    pub jwt:      Arc<logisticos_auth::jwt::JwtService>,
}

pub fn router(state: Arc<AppState>, handins: PgCashHandinRepository) -> Router {
    // Health stays outside the auth layer: container healthchecks `curl -sf`
    // these, and a 401 reads as a dead service. An open incident on this
    // platform has eight services showing red for eleven days for exactly that.
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );

    Router::new()
        .merge(health::routes())
        .merge(couriers::routes().layer(auth_layer.clone()).with_state(state))
        .merge(cash_handins::routes().layer(auth_layer).with_state(Arc::new(handins)))
}
