//! The activity log.

use sqlx::PgPool;

use crate::common::ids::new_id;

#[derive(Default)]
pub struct Entry<'a> {
    pub user_id: Option<&'a str>,
    pub organization_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub target: Option<(&'a str, &'a str)>,
    pub action: &'a str,
    pub message: String,
}

/// The action already happened: a failed entry does not undo it, but it is not hidden either.
pub async fn log(db: &PgPool, e: Entry<'_>) {
    let saved = sqlx::query(
        "insert into activity (id, organization_id, user_id, action, target_type, target_id, project_id, message)
         values ($1, coalesce($2, (select organization_id from project where id = $3)), $4, $5, $6, $7, $3, $8)",
    )
    .bind(new_id())
    .bind(e.organization_id)
    .bind(e.project_id)
    .bind(e.user_id)
    .bind(e.action)
    .bind(e.target.map(|t| t.0))
    .bind(e.target.map(|t| t.1))
    .bind(e.message)
    .execute(db)
    .await;
    if let Err(error) = saved {
        tracing::error!("Activity not recorded ({}): {error}", e.action);
    }
}
