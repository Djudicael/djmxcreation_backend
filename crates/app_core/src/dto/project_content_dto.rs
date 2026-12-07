use jiff::Timestamp;
use uuid::Uuid;

use super::content_dto::ContentDto;

#[derive(Default, Debug, Clone)]
pub struct ProjectContentDto {
    pub id: Option<Uuid>,
    pub project_id: Uuid,
    pub content: Option<ContentDto>,
    pub created_on: Option<Timestamp>,
}

impl ProjectContentDto {
    pub fn new(
        id: Option<Uuid>,
        project_id: Uuid,
        content: Option<ContentDto>,
        created_on: Option<Timestamp>,
    ) -> Self {
        Self {
            id,
            project_id,
            content,
            created_on,
        }
    }
}
