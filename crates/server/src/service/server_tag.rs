use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};

use crate::entity::server_tag;
use crate::error::AppError;

pub const MAX_TAGS: usize = 8;
pub const MAX_TAG_LEN: usize = 16;

pub fn validate_tags(raw: &[String]) -> Result<Vec<String>, AppError> {
    if raw.len() > MAX_TAGS {
        return Err(AppError::Validation(format!("at most {MAX_TAGS} tags")));
    }
    let mut seen = std::collections::BTreeSet::new();
    for tag in raw {
        let trimmed = tag.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_TAG_LEN {
            return Err(AppError::Validation(format!(
                "tag '{trimmed}' exceeds {MAX_TAG_LEN} chars"
            )));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(AppError::Validation(format!(
                "tag '{trimmed}' contains invalid characters"
            )));
        }
        seen.insert(trimmed);
    }
    Ok(seen.into_iter().collect())
}

pub async fn list_tags(db: &DatabaseConnection, server_id: &str) -> Result<Vec<String>, AppError> {
    let rows = server_tag::Entity::find()
        .filter(server_tag::Column::ServerId.eq(server_id))
        .order_by_asc(server_tag::Column::Tag)
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|r| r.tag).collect())
}

pub async fn set_tags(
    db: &DatabaseConnection,
    server_id: &str,
    tags: Vec<String>,
) -> Result<Vec<String>, AppError> {
    let normalized = validate_tags(&tags)?;
    let txn = db.begin().await?;
    server_tag::Entity::delete_many()
        .filter(server_tag::Column::ServerId.eq(server_id))
        .exec(&txn)
        .await?;
    for tag in &normalized {
        server_tag::ActiveModel {
            server_id: Set(server_id.to_string()),
            tag: Set(tag.clone()),
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::server;
    use crate::test_utils::setup_test_db;
    use chrono::{TimeZone, Utc};
    use sea_orm::ConnectionTrait;

    // Seed a minimal `servers` row so tag rows have a valid parent id.
    async fn seed_server(db: &DatabaseConnection, id: &str) {
        let now = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        server::ActiveModel {
            id: Set(id.to_string()),
            name: Set(format!("srv-{id}")),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(0),
            protocol_version: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert test server should succeed");
    }

    // set_tags persists the normalized tags and returns them.
    #[tokio::test]
    async fn set_tags_inserts_and_returns_normalized() {
        let (db, _tmp) = setup_test_db().await;
        seed_server(&db, "s1").await;
        let returned = set_tags(&db, "s1", vec!["  prod ".into(), "web".into()])
            .await
            .unwrap();
        assert_eq!(returned, vec!["prod", "web"]);
        // Persisted state matches the normalized, sorted result.
        assert_eq!(list_tags(&db, "s1").await.unwrap(), vec!["prod", "web"]);
    }

    // set_tags replaces the previous tag set rather than appending.
    #[tokio::test]
    async fn set_tags_replaces_existing() {
        let (db, _tmp) = setup_test_db().await;
        seed_server(&db, "s1").await;
        set_tags(&db, "s1", vec!["old1".into(), "old2".into()])
            .await
            .unwrap();
        set_tags(&db, "s1", vec!["new1".into()]).await.unwrap();
        // Only the new tag remains after replacement.
        assert_eq!(list_tags(&db, "s1").await.unwrap(), vec!["new1"]);
    }

    // set_tags with an empty list clears all existing tags for the server.
    #[tokio::test]
    async fn set_tags_empty_clears_all() {
        let (db, _tmp) = setup_test_db().await;
        seed_server(&db, "s1").await;
        set_tags(&db, "s1", vec!["a".into(), "b".into()])
            .await
            .unwrap();
        let returned = set_tags(&db, "s1", vec![]).await.unwrap();
        assert!(returned.is_empty());
        assert!(list_tags(&db, "s1").await.unwrap().is_empty());
    }

    // set_tags only affects the target server, leaving other servers' tags intact.
    #[tokio::test]
    async fn set_tags_scoped_to_server() {
        let (db, _tmp) = setup_test_db().await;
        seed_server(&db, "s1").await;
        seed_server(&db, "s2").await;
        set_tags(&db, "s1", vec!["keep".into()]).await.unwrap();
        set_tags(&db, "s2", vec!["replace".into()]).await.unwrap();
        // s1's tags are untouched by the s2 write.
        assert_eq!(list_tags(&db, "s1").await.unwrap(), vec!["keep"]);
        assert_eq!(list_tags(&db, "s2").await.unwrap(), vec!["replace"]);
    }

    // Deleting a server cascades to its tag rows when FK enforcement is on.
    #[tokio::test]
    async fn deleting_server_cascades_tags() {
        let (db, _tmp) = setup_test_db().await;
        // setup_test_db does not enable FK enforcement, so turn it on for this test.
        db.execute_unprepared("PRAGMA foreign_keys=ON")
            .await
            .unwrap();
        seed_server(&db, "s1").await;
        set_tags(&db, "s1", vec!["t1".into(), "t2".into()])
            .await
            .unwrap();
        server::Entity::delete_by_id("s1")
            .exec(&db)
            .await
            .unwrap();
        // Cascade removed all tag rows belonging to the deleted server.
        let remaining = server_tag::Entity::find().all(&db).await.unwrap();
        assert!(remaining.is_empty());
    }
}
