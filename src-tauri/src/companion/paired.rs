//! CRUD for `paired_devices` via sqlx.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub paired_at: i64,
    pub last_seen_at: Option<i64>,
    pub push_token: Option<String>,
    pub revoked_at: Option<i64>,
}

/// Active paired device with its static X25519 key for push encryption.
#[derive(Debug, Clone)]
pub struct PairedPushTarget {
    pub id: String,
    pub static_pk: [u8; 32],
    pub push_token: String,
}

#[allow(clippy::too_many_arguments)]
pub async fn insert(
    pool: &SqlitePool,
    id: &str,
    name: &str,
    platform: &str,
    static_pk: &[u8],
    signing_pk: &[u8],
    paired_at: i64,
    push_token: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR REPLACE INTO paired_devices
         (id, name, platform, static_pk, signing_pk, paired_at, last_seen_at, push_token, revoked_at)
         VALUES (?, ?, ?, ?, ?, ?, NULL, ?, NULL)",
    )
    .bind(id)
    .bind(name)
    .bind(platform)
    .bind(static_pk)
    .bind(signing_pk)
    .bind(paired_at)
    .bind(push_token)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<PairedDevice>, sqlx::Error> {
    let rows = sqlx::query_as::<
        _,
        (String, String, String, i64, Option<i64>, Option<String>, Option<i64>),
    >(
        "SELECT id, name, platform, paired_at, last_seen_at, push_token, revoked_at
         FROM paired_devices WHERE revoked_at IS NULL ORDER BY paired_at DESC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, name, platform, paired_at, last_seen_at, push_token, revoked_at)| PairedDevice {
                id,
                name,
                platform,
                paired_at,
                last_seen_at,
                push_token,
                revoked_at,
            },
        )
        .collect())
}

pub async fn list_push_targets(pool: &SqlitePool) -> Result<Vec<PairedPushTarget>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, Vec<u8>, String)>(
        "SELECT id, static_pk, push_token FROM paired_devices
         WHERE revoked_at IS NULL AND push_token IS NOT NULL AND push_token != ''",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, pk, push_token)| {
            if pk.len() != 32 {
                return None;
            }
            let mut static_pk = [0u8; 32];
            static_pk.copy_from_slice(&pk);
            Some(PairedPushTarget {
                id,
                static_pk,
                push_token,
            })
        })
        .collect())
}

pub async fn revoke(pool: &SqlitePool, id: &str, now: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE paired_devices SET revoked_at = ? WHERE id = ?")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn touch_last_seen(pool: &SqlitePool, id: &str, now: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE paired_devices SET last_seen_at = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn fetch_static_pk(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<[u8; 32]>, sqlx::Error> {
    let row = sqlx::query_as::<_, (Vec<u8>,)>(
        "SELECT static_pk FROM paired_devices WHERE id = ? AND revoked_at IS NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(bytes,)| {
        if bytes.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            Some(out)
        } else {
            None
        }
    }))
}

pub async fn set_push_token(
    pool: &SqlitePool,
    id: &str,
    token: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE paired_devices SET push_token = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(token)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fresh_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for m in crate::db::migrations() {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        pool
    }

    #[tokio::test]
    async fn insert_with_push_token_and_fetch_targets() {
        let pool = fresh_pool().await;
        insert(
            &pool,
            "p1",
            "Phone",
            "ios",
            &[1u8; 32],
            &[2u8; 32],
            100,
            Some("apns-tok"),
        )
        .await
        .unwrap();
        let targets = list_push_targets(&pool).await.unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "p1");
        assert_eq!(targets[0].static_pk, [1u8; 32]);
        assert_eq!(targets[0].push_token, "apns-tok");

        set_push_token(&pool, "p1", None).await.unwrap();
        assert!(list_push_targets(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn revoked_device_static_pk_returns_none() {
        let pool = fresh_pool().await;
        insert(&pool, "p1", "Phone", "ios", &[1u8; 32], &[2u8; 32], 0, None)
            .await
            .unwrap();
        assert_eq!(fetch_static_pk(&pool, "p1").await.unwrap(), Some([1u8; 32]));
        revoke(&pool, "p1", 10).await.unwrap();
        assert_eq!(fetch_static_pk(&pool, "p1").await.unwrap(), None);
    }
}
