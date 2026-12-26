//! Invitation emails, for people invited by an email address that isn't on Silicon Accounts yet.
//! Sent through Postmark when `WRITE_POSTMARK_TOKEN` is set; otherwise they stay in the outbox
//! (local development reads them from `GET /v1/dev/outbox`).

use std::time::Duration;

use serde_json::json;

use crate::state::AppState;

pub async fn queue(state: &AppState, to: &str, subject: &str, body: &str) -> sqlx::Result<()> {
    sqlx::query("insert into email_outbox (to_email, subject, text_body) values ($1, $2, $3)")
        .bind(to)
        .bind(subject)
        .bind(body)
        .execute(&state.db)
        .await?;
    Ok(())
}

/// How long one email stays with the copy that is sending it. Longer than sending may take.
const LEASE_SECONDS: f64 = 60.0;

pub async fn worker(state: AppState) {
    crate::timed::every(&state, Duration::from_secs(5), "sending email", || async {
        match &state.config.postmark_token {
            Some(token) => send_due(&state, token).await,
            None => Ok(()),
        }
    })
    .await;
}

/// Sends what is due, one email at a time. Taking an email moves it into the future, so no other copy takes
/// it while this one asks Postmark; no transaction stays open meanwhile.
///
/// Postmark has no way to recognise an email it got before. So if this copy is killed after Postmark took an
/// email and before that is written down here, the next copy sends that one email again.
async fn send_due(state: &AppState, token: &str) -> anyhow::Result<()> {
    while !state.stopping.begun() {
        let due: Option<(i64, String, String, String, i32)> = sqlx::query_as(
            "update email_outbox set next_at = now() + make_interval(secs => $1)
             where id = (select id from email_outbox where status = 'pending' and next_at <= now() order by id limit 1 for update skip locked)
             returning id, to_email, subject, text_body, attempts",
        )
        .bind(LEASE_SECONDS)
        .fetch_optional(&state.db)
        .await?;
        let Some((id, to, subject, body, attempts)) = due else { break };
        let result = state
            .http
            .post(&state.config.postmark_url)
            .header("X-Postmark-Server-Token", token)
            .json(&json!({ "From": state.config.mail_from, "To": to, "Subject": subject, "TextBody": body, "MessageStream": "outbound" }))
            .timeout(Duration::from_secs(20))
            .send()
            .await;
        match result {
            Ok(r) if r.status().is_success() => {
                sqlx::query("update email_outbox set status = 'sent', sent_at = now() where id = $1").bind(id).execute(&state.db).await?;
            }
            Ok(r) => {
                let error = format!("{}: {}", r.status(), r.text().await.unwrap_or_default());
                let status = if attempts >= 5 { "failed" } else { "pending" };
                sqlx::query("update email_outbox set status = $2, attempts = attempts + 1, last_error = $3, next_at = now() + interval '5 seconds' where id = $1")
                    .bind(id)
                    .bind(status)
                    .bind(error)
                    .execute(&state.db)
                    .await?;
            }
            Err(e) => {
                sqlx::query("update email_outbox set attempts = attempts + 1, last_error = $2, next_at = now() + interval '5 seconds' where id = $1")
                    .bind(id)
                    .bind(e.to_string())
                    .execute(&state.db)
                    .await?;
            }
        }
    }
    Ok(())
}
