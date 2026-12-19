//! Persist old Ed25519 signing keys for a short retention window after
//! rotation. A paired phone may still hold the desktop's previous pk in its
//! device cache; until it refetches identity from the relay, any outbound
//! frame it verifies with the old pk must remain verifiable. We keep the
//! old sk so the desktop can re-sign unacknowledged WS frames under the
//! old key during that grace period, if needed.
//!
//! After `expires_at` the row is swept by the `purge_expired` helper; the
//! old sk never leaves the keychain → DB → here → delete path.

use sqlx::SqlitePool;

pub const RETENTION_MS: i64 = 48 * 60 * 60 * 1000;

pub async fn insert(
    pool: &SqlitePool,
    old_sk: &[u8; 32],
    old_pk: &[u8; 32],
    new_pk: &[u8; 32],
    rotated_at: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO identity_rotations
         (old_signing_sk, old_signing_pk, new_signing_pk, rotated_at, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&old_sk[..])
    .bind(&old_pk[..])
    .bind(&new_pk[..])
    .bind(rotated_at)
    .bind(rotated_at + RETENTION_MS)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn purge_expired(pool: &SqlitePool, now: i64) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM identity_rotations WHERE expires_at < ?")
        .bind(now)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// Returns the still-valid old signing sk for a given old public key, if
/// any. Consumers use this when a phone's cached pk differs from the
/// current one: if we still hold the matching sk (within 48h), we can
/// re-sign a frame with it instead of forcing an identity rotation round
/// trip right now.
pub async fn find_old_sk_by_pk(
    pool: &SqlitePool,
    old_pk: &[u8; 32],
    now: i64,
) -> Result<Option<[u8; 32]>, sqlx::Error> {
    let row = sqlx::query_as::<_, (Vec<u8>,)>(
        "SELECT old_signing_sk FROM identity_rotations
         WHERE old_signing_pk = ? AND expires_at >= ?
         ORDER BY rotated_at DESC LIMIT 1",
    )
    .bind(&old_pk[..])
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(v,)| {
        if v.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&v);
            Some(out)
        } else {
            None
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn setup() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE identity_rotations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                old_signing_sk BLOB NOT NULL,
                old_signing_pk BLOB NOT NULL,
                new_signing_pk BLOB NOT NULL,
                rotated_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn insert_then_lookup_within_window() {
        let pool = setup().await;
        let old_sk = [7u8; 32];
        let old_pk = [8u8; 32];
        let new_pk = [9u8; 32];
        insert(&pool, &old_sk, &old_pk, &new_pk, 1000).await.unwrap();
        let got = find_old_sk_by_pk(&pool, &old_pk, 1000 + 1).await.unwrap();
        assert_eq!(got, Some(old_sk));
    }

    #[tokio::test]
    async fn expired_row_is_not_returned_and_gets_purged() {
        let pool = setup().await;
        let old_sk = [1u8; 32];
        let old_pk = [2u8; 32];
        insert(&pool, &old_sk, &old_pk, &[3u8; 32], 1000)
            .await
            .unwrap();
        let after_expiry = 1000 + RETENTION_MS + 1;
        let got = find_old_sk_by_pk(&pool, &old_pk, after_expiry).await.unwrap();
        assert_eq!(got, None);
        let purged = purge_expired(&pool, after_expiry).await.unwrap();
        assert_eq!(purged, 1);
    }
}
