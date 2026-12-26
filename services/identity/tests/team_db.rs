//! Team changes against a real database: the last-admin rule under concurrent
//! changes, and sign-ins ending. Skipped locally when DATABASE_URL is unset;
//! fatal in CI.

use logisticos_identity::domain::repositories::{TeamChange, TeamEdit, TeamReach, UserRepository};
use logisticos_identity::infrastructure::db::PgUserRepository;
use logisticos_types::{TenantId, UserId};
use sqlx::PgPool;
use uuid::Uuid;

const ALL: TeamReach = TeamReach { staff: true, vendors: true };

struct World {
    users: PgUserRepository,
    pool:  PgPool,
}

async fn world() -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPool::connect(&db).await.expect("connect");
    Some(World { users: PgUserRepository::new(pool.clone()), pool })
}

impl World {
    async fn tenant(&self) -> TenantId {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'Acme', $2, 'o@test.invalid')")
            .bind(id).bind(format!("t-{}", id.simple())).execute(&self.pool).await.expect("tenant");
        TenantId::from_uuid(id)
    }

    async fn user(&self, tenant: &TenantId, role: &str) -> UserId {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
             VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY[$4], TRUE)",
        )
        .bind(id).bind(tenant.inner()).bind(format!("u-{}@test.invalid", id.simple())).bind(role)
        .execute(&self.pool).await.expect("user");
        UserId::from_uuid(id)
    }

    async fn edit(&self, tenant: &TenantId, id: &UserId, edit: TeamEdit) -> TeamChange {
        self.users.edit_team_user(tenant, id, &edit, ALL).await.expect("edit")
    }

    async fn active_admins(&self, tenant: &TenantId) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM identity.users
              WHERE tenant_id = $1 AND is_active AND roles && '{admin,tenant_admin}'",
        )
        .bind(tenant.inner()).fetch_one(&self.pool).await.expect("count")
    }
}

#[tokio::test]
async fn two_admins_changed_at_once_leave_one() {
    let Some(w) = world().await else { return };
    for edit in [TeamEdit::Active(false), TeamEdit::Role("finance".into())] {
        for _ in 0..5 {
            let t = w.tenant().await;
            let (a, b) = (w.user(&t, "admin").await, w.user(&t, "tenant_admin").await);
            let (x, y) = tokio::join!(w.edit(&t, &a, edit.clone()), w.edit(&t, &b, edit.clone()));
            assert!(
                matches!(x, TeamChange::LastAdmin) != matches!(y, TeamChange::LastAdmin),
                "{x:?} / {y:?}"
            );
            assert_eq!(w.active_admins(&t).await, 1);
        }
    }
}

#[tokio::test]
async fn a_change_is_stored_and_switching_off_ends_earlier_sign_ins() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let staff = w.user(&t, "finance").await;
    w.user(&t, "admin").await;
    assert!(matches!(w.edit(&t, &staff, TeamEdit::Role("readonly".into())).await, TeamChange::Changed(_)));
    assert!(w.users.sessions_valid_from(&staff).await.expect("read").is_none());
    assert!(matches!(w.edit(&t, &staff, TeamEdit::Active(false)).await, TeamChange::Changed(_)));
    let user = w.users.find_by_id(&staff).await.expect("find").expect("user");
    assert_eq!((user.roles, user.is_active), (vec!["readonly".to_owned()], false));
    assert!(w.users.sessions_valid_from(&staff).await.expect("read").is_some());

    assert!(matches!(w.edit(&t, &staff, TeamEdit::Active(true)).await, TeamChange::Changed(_)));
    assert!(w.users.find_by_id(&staff).await.expect("find").expect("user").is_active);
}

#[tokio::test]
async fn saving_an_older_copy_undoes_no_team_change() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let staff = w.user(&t, "tenant_admin").await;
    w.user(&t, "admin").await;
    let mut older = w.users.find_by_id(&staff).await.expect("find").expect("user");
    w.edit(&t, &staff, TeamEdit::Role("readonly".into())).await;
    w.edit(&t, &staff, TeamEdit::Active(false)).await;

    older.first_name = "New".into();
    w.users.save(&older).await.expect("save");
    let user = w.users.find_by_id(&staff).await.expect("find").expect("user");
    assert_eq!((user.first_name.as_str(), user.roles, user.is_active), ("New", vec!["readonly".to_owned()], false));
}

#[tokio::test]
async fn another_companys_user_is_not_found() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let staff = w.user(&a, "finance").await;
    assert!(matches!(w.edit(&b, &staff, TeamEdit::Active(false)).await, TeamChange::NotFound));
    assert!(w.users.find_by_id(&staff).await.expect("find").expect("user").is_active);
}

#[tokio::test]
async fn signed_in_means_a_linked_sign_in() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let (linked, other) = (w.user(&t, "finance").await, w.user(&t, "finance").await);
    sqlx::query(
        "INSERT INTO identity.auth_identities (user_id, provider, provider_subject, email_at_link)
         VALUES ($1, 'firebase', $2, 'a@test.invalid')",
    )
    .bind(linked.inner()).bind(Uuid::new_v4().to_string()).execute(&w.pool).await.expect("identity");
    let ids = w.users.signed_in_ids(&t).await.expect("ids");
    assert!(ids.contains(&linked) && !ids.contains(&other));
}
