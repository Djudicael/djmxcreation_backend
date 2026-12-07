use app_core::dto::{project_dto::ProjectDto, project_with_thumbnail_dto::ProjectWithThumbnailDto};
use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use super::{value_to_content, value_to_metadata};

#[derive(Debug, Clone)]
pub struct ProjectWithThumbnail {
    pub id: Option<Uuid>,
    pub metadata: Option<Value>,
    pub created_on: Timestamp,
    pub updated_on: Option<Timestamp>,
    pub description: Option<serde_json::Value>,
    pub visible: bool,
    pub adult: bool,
    pub thumbnail_content: Option<Value>,
    pub thumbnail_created_on: Option<Timestamp>,
}

impl From<ProjectWithThumbnail> for ProjectWithThumbnailDto {
    fn from(value: ProjectWithThumbnail) -> Self {
        Self::new(
            value.id,
            value.metadata.and_then(value_to_metadata),
            value.visible,
            value.adult,
            Some(value.created_on),
            value.updated_on,
            value.thumbnail_content.and_then(value_to_content),
        )
    }
}

impl From<ProjectWithThumbnail> for ProjectDto {
    fn from(value: ProjectWithThumbnail) -> Self {
        Self::new()
            .id(value.id)
            .metadata(value.metadata.and_then(value_to_metadata))
            .description(value.description)
            .visible(value.visible)
            .adult(value.adult)
            .created_on(Some(value.created_on))
            .updated_on(value.updated_on)
    }
}
