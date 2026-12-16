//! Evidence 的持久化、结构化载荷与只读查询。

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEvidence {
    pub kind: String,
    pub artifact_location: String,
    pub content_hash: String,
    pub description: String,
    pub payload_json: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EvidenceRecord {
    pub id: String,
    pub work_item_id: String,
    pub kind: String,
    pub artifact_location: String,
    pub content_hash: String,
    pub description: String,
    pub payload_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl WorkStore {
    pub fn add_evidence(
        &self,
        work_item_id: &str,
        kind: &str,
        artifact_location: &str,
        content_hash: &str,
        description: &str,
    ) -> anyhow::Result<EvidenceRecord> {
        self.add_evidence_with_payload(
            work_item_id,
            kind,
            artifact_location,
            content_hash,
            description,
            None,
        )
    }

    pub fn add_evidence_with_payload(
        &self,
        work_item_id: &str,
        kind: &str,
        artifact_location: &str,
        content_hash: &str,
        description: &str,
        payload_json: Option<&str>,
    ) -> anyhow::Result<EvidenceRecord> {
        let evidence = EvidenceRecord {
            id: Uuid::new_v4().to_string(),
            work_item_id: work_item_id.to_owned(),
            kind: kind.to_owned(),
            artifact_location: artifact_location.to_owned(),
            content_hash: content_hash.to_owned(),
            description: description.to_owned(),
            payload_json: payload_json.map(str::to_owned),
            created_at: Utc::now(),
        };

        self.connection.execute(
            "INSERT INTO evidence
             (id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                evidence.id,
                evidence.work_item_id,
                evidence.kind,
                evidence.artifact_location,
                evidence.content_hash,
                evidence.description,
                evidence.payload_json,
                evidence.created_at.to_rfc3339()
            ],
        )?;

        Ok(evidence)
    }

    pub fn evidence_for_work_item(
        &self,
        work_item_id: &str,
    ) -> anyhow::Result<Vec<EvidenceRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at
             FROM evidence WHERE work_item_id = ?1 ORDER BY created_at",
        )?;

        let records = statement
            .query_map([work_item_id], |row| {
                let created_at = row.get::<_, String>(7)?;
                let created_at = DateTime::parse_from_rfc3339(&created_at).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;

                Ok(EvidenceRecord {
                    id: row.get(0)?,
                    work_item_id: row.get(1)?,
                    kind: row.get(2)?,
                    artifact_location: row.get(3)?,
                    content_hash: row.get(4)?,
                    description: row.get(5)?,
                    payload_json: row.get(6)?,
                    created_at: created_at.with_timezone(&Utc),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(records)
    }

    pub fn evidence_for_work_item_page(
        &self,
        work_item_id: &str,
        after: Option<(DateTime<Utc>, String)>,
        limit: usize,
    ) -> anyhow::Result<Vec<EvidenceRecord>> {
        let has_cursor = after.is_some();
        let (created_at, id) = after
            .map(|(created_at, id)| (created_at.to_rfc3339(), id))
            .unwrap_or_default();
        let limit = i64::try_from(limit).context("Evidence 分页大小超出范围")?;
        let mut statement = self.connection.prepare(
            "SELECT id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at
             FROM evidence
             WHERE work_item_id = ?1
               AND (?2 = 0 OR created_at > ?3 OR (created_at = ?3 AND id > ?4))
             ORDER BY created_at, id LIMIT ?5",
        )?;
        let records = statement
            .query_map(
                params![work_item_id, has_cursor as i64, created_at, id, limit],
                |row| {
                    let created_at = row.get::<_, String>(7)?;
                    let created_at =
                        DateTime::parse_from_rfc3339(&created_at).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                7,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                    Ok(EvidenceRecord {
                        id: row.get(0)?,
                        work_item_id: row.get(1)?,
                        kind: row.get(2)?,
                        artifact_location: row.get(3)?,
                        content_hash: row.get(4)?,
                        description: row.get(5)?,
                        payload_json: row.get(6)?,
                        created_at: created_at.with_timezone(&Utc),
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(records)
    }

    pub fn evidence_by_id(&self, id: &str) -> anyhow::Result<Option<EvidenceRecord>> {
        self
            .connection
            .query_row(
                "SELECT id, work_item_id, kind, artifact_location, content_hash, description, payload_json, created_at
                 FROM evidence WHERE id = ?1",
                [id],
                |row| {
                    let created_at = row.get::<_, String>(7)?;
                    let created_at = DateTime::parse_from_rfc3339(&created_at).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            7,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                    Ok(EvidenceRecord {
                        id: row.get(0)?,
                        work_item_id: row.get(1)?,
                        kind: row.get(2)?,
                        artifact_location: row.get(3)?,
                        content_hash: row.get(4)?,
                        description: row.get(5)?,
                        payload_json: row.get(6)?,
                        created_at: created_at.with_timezone(&Utc),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn delete_evidence_for_work_item(&self, work_item_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "DELETE FROM evidence WHERE work_item_id = ?1",
            [work_item_id],
        )?;
        Ok(())
    }
}
