use app_core::{
    dto::{metadata_dto::MetadataDto, project_dto::ProjectDto},
    project::project_service::DynIProjectService,
    view::{
        content_view::ContentView, project_payload::ProjectPayload, project_view::ProjectView,
        projects_view::ProjectsView, spotlight_view::SpotlightView,
    },
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query},
    routing::{delete, get, patch, post, put},
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::{
    error::error::{ApiResult, Error},
    service::service_register::ServiceRegister,
    validation::{detect_media_mime, validate_file_name, validate_pagination},
};

/// Maximum allowed size for multipart file uploads (50 MB).
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

pub struct ProjectRouter;

#[derive(Deserialize)]
pub struct Params {
    id: Uuid,
    content_id: Uuid,
}

fn default_page() -> i64 {
    1
}

fn default_size() -> i64 {
    10
}

fn default_visible() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(default)]
pub struct PaginationQueryParams {
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_size")]
    pub size: i64,
    pub adult: Option<bool>,
    #[serde(default = "default_visible")]
    pub visible: bool,
}

impl Default for PaginationQueryParams {
    fn default() -> Self {
        Self {
            page: default_page(),
            size: default_size(),
            adult: None,
            visible: default_visible(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectToAdd {
    project_id: Uuid,
}

impl ProjectRouter {
    pub fn new_router(service_register: ServiceRegister) -> Router {
        Router::new()
            .merge(super::media_router::router(service_register.clone()))
            .route(
                "/v1/projects",
                post(Self::create_project).get(Self::get_projects),
            )
            .route("/v2/projects", get(Self::get_projects_with_filter))
            .route(
                "/v1/projects/{id}/contents",
                patch(Self::add_project).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
            )
            .route("/v1/projects/{id}", put(Self::update_project))
            .route(
                "/v1/projects/{id}/thumbnails/{content_id}",
                put(Self::add_thumbnail_to_project),
            )
            .route(
                "/v1/projects/{id}",
                get(Self::find_project).delete(Self::delete_project),
            )
            .route(
                "/v1/projects/{id}/contents/{content_id}",
                delete(Self::delete_content_project),
            )
            .route(
                "/v1/projects/spotlights",
                post(Self::add_spotlight).get(Self::get_spotlights),
            )
            .route(
                "/v1/projects/spotlights/{id}",
                get(Self::get_spotlight).delete(Self::delete_spotlight),
            )
            .layer(Extension(service_register.project_service))
    }

    pub async fn get_projects(
        Extension(project_service): Extension<DynIProjectService>,
    ) -> ApiResult<Json<Vec<ProjectView>>> {
        let projects = project_service.get_portfolio_projects().await?;
        Ok(Json(projects))
    }

    pub async fn get_projects_with_filter(
        Extension(project_service): Extension<DynIProjectService>,
        admin: Option<Extension<crate::auth::AdminIdentity>>,
        Query(pagination): Query<PaginationQueryParams>,
    ) -> ApiResult<Json<ProjectsView>> {
        if !pagination.visible && admin.is_none() {
            return Err(Error::Forbidden);
        }
        validate_pagination(pagination.page, pagination.size)?;
        let projects = project_service
            .get_projects_with_filter(
                pagination.page,
                pagination.size,
                pagination.adult,
                pagination.visible,
            )
            .await?;
        Ok(Json(projects))
    }

    pub async fn create_project(
        Extension(project_service): Extension<DynIProjectService>,
        Json(body): Json<MetadataDto>,
    ) -> ApiResult<Json<ProjectView>> {
        let new_project = project_service.create_project(&body).await?;
        Ok(Json(new_project))
    }

    pub async fn add_project(
        Extension(project_service): Extension<DynIProjectService>,
        Path(id): Path<Uuid>,
        mut form: Multipart,
    ) -> ApiResult<Json<Vec<ContentView>>> {
        let mut contents: Vec<ContentView> = vec![];

        while let Some(field) = form.next_field().await? {
            let file_name = {
                let uuid = Uuid::new_v4();
                match field.file_name() {
                    Some(name) => {
                        validate_file_name(name)?;
                        format!("{uuid}-{name}")
                    }
                    None => uuid.to_string(),
                }
            };
            debug!(project_id = %id, file_name = %file_name, "uploading file");

            let bytes = field.bytes().await.map_err(|e| {
                warn!(error = ?e, "failed to read multipart field bytes");
                e
            })?;
            let mime = detect_media_mime(&bytes).ok_or_else(|| {
                Error::BadRequest(
                    "unsupported file format; use JPEG, PNG, WebP, AVIF, GIF, MP4, or WebM"
                        .to_string(),
                )
            })?;

            let content_view = project_service
                .add_project(id, file_name, Some(mime.to_string()), bytes.into())
                .await?;
            contents.push(content_view);
        }

        if contents.is_empty() {
            return Err(Error::BadRequest(
                "multipart upload must contain at least one file".to_string(),
            ));
        }

        Ok(Json(contents))
    }

    pub async fn update_project(
        Extension(project_service): Extension<DynIProjectService>,
        Path(id): Path<Uuid>,
        Json(project): Json<ProjectPayload>,
    ) -> ApiResult<()> {
        project_service
            .update_project(id, &ProjectDto::from(project))
            .await?;
        Ok(())
    }

    pub async fn find_project(
        Path(id): Path<Uuid>,
        Extension(project_service): Extension<DynIProjectService>,
        admin: Option<Extension<crate::auth::AdminIdentity>>,
    ) -> ApiResult<Json<ProjectView>> {
        let project = project_service.find_project(id).await?;
        if !project.visible && admin.is_none() {
            return Err(Error::NotFound("project not found".into()));
        }
        Ok(Json(project))
    }

    pub async fn delete_project(
        Path(id): Path<Uuid>,
        Extension(project_service): Extension<DynIProjectService>,
    ) -> ApiResult<()> {
        project_service.delete_project(id).await?;
        Ok(())
    }

    pub async fn delete_content_project(
        Path(Params { id, content_id }): Path<Params>,
        Extension(project_service): Extension<DynIProjectService>,
    ) -> ApiResult<()> {
        project_service
            .delete_project_content(id, content_id)
            .await?;
        Ok(())
    }

    pub async fn add_thumbnail_to_project(
        Path(Params { id, content_id }): Path<Params>,
        Extension(project_service): Extension<DynIProjectService>,
    ) -> ApiResult<Json<ContentView>> {
        let thumbnail = project_service
            .add_thumbnail_to_project(id, content_id)
            .await?;
        Ok(Json(thumbnail))
    }

    pub async fn get_spotlights(
        Extension(project_service): Extension<DynIProjectService>,
        admin: Option<Extension<crate::auth::AdminIdentity>>,
    ) -> ApiResult<Json<Vec<SpotlightView>>> {
        let spotlights = project_service.get_spotlights(admin.is_some()).await?;
        Ok(Json(spotlights))
    }

    pub async fn get_spotlight(
        Extension(project_service): Extension<DynIProjectService>,
        admin: Option<Extension<crate::auth::AdminIdentity>>,
        Path(spotlight_id): Path<Uuid>,
    ) -> ApiResult<Json<SpotlightView>> {
        let spotlight = project_service
            .get_spotlight(spotlight_id, admin.is_some())
            .await?;
        Ok(Json(spotlight))
    }

    pub async fn add_spotlight(
        Extension(project_service): Extension<DynIProjectService>,
        Json(payload): Json<ProjectToAdd>,
    ) -> ApiResult<Json<SpotlightView>> {
        let spotlight = project_service.add_spotlight(payload.project_id).await?;
        Ok(Json(spotlight))
    }

    pub async fn delete_spotlight(
        Extension(project_service): Extension<DynIProjectService>,
        Path(spotlight_id): Path<Uuid>,
    ) -> ApiResult<()> {
        project_service.delete_spotlight(spotlight_id).await?;
        Ok(())
    }
}
