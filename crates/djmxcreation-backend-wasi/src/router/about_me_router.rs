use crate::{
    error::error::{ApiResult, Error},
    service::service_register::ServiceRegister,
    validation::{detect_image_mime, validate_file_name},
};
use app_core::{
    about_me::about_me_service::DynIAboutMeService,
    dto::about_me_dto::AboutMeDto,
    view::{about_me_view::AboutMeView, me_view::MeView},
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path},
    routing::{get, post, put},
};
use uuid::Uuid;

/// Maximum allowed size for profile picture uploads (32 MiB).
const MAX_PROFILE_IMAGE_BYTES: usize = 32 * 1024 * 1024;

pub struct AboutMeRouter;

impl AboutMeRouter {
    pub fn new_router(service_register: ServiceRegister) -> Router {
        Router::new()
            .route("/v1/me", get(AboutMeRouter::get_about_me))
            .route(
                "/v1/me/{id}",
                put(AboutMeRouter::update_about_me).delete(AboutMeRouter::delete_image_about_me),
            )
            .route(
                "/v1/me/{id}/image",
                post(AboutMeRouter::add_image_profile_to_about_me)
                    .layer(DefaultBodyLimit::max(MAX_PROFILE_IMAGE_BYTES)),
            )
            .layer(Extension(service_register.about_me_service))
    }

    pub async fn get_about_me(
        Extension(about_me_service): Extension<DynIAboutMeService>,
    ) -> ApiResult<Json<MeView>> {
        let about_me = about_me_service.about_me().await?;
        Ok(Json(about_me))
    }

    pub async fn update_about_me(
        Extension(about_me_service): Extension<DynIAboutMeService>,
        Path(id): Path<Uuid>,
        Json(body): Json<AboutMeView>,
    ) -> ApiResult<Json<MeView>> {
        let about_me = about_me_service
            .update_me(id, &AboutMeDto::from(body))
            .await?;
        Ok(Json(about_me))
    }
    pub async fn delete_image_about_me(
        Extension(about_me_service): Extension<DynIAboutMeService>,
        Path(id): Path<Uuid>,
    ) -> ApiResult<()> {
        about_me_service.delete_photo(id).await?;
        Ok(())
    }

    pub async fn add_image_profile_to_about_me(
        Extension(about_me_service): Extension<DynIAboutMeService>,
        Path(id): Path<Uuid>,
        mut form: Multipart,
    ) -> ApiResult<()> {
        let field = form.next_field().await?.ok_or_else(|| {
            Error::BadRequest("multipart upload must contain an image file".to_string())
        })?;
        let uuid_v4 = Uuid::new_v4().to_string();
        let file_name = match field.file_name() {
            Some(name) => {
                validate_file_name(name)?;
                format!("{uuid_v4}-{name}")
            }
            None => uuid_v4,
        };
        let bytes = field.bytes().await?;
        let mime = detect_image_mime(&bytes).ok_or_else(|| {
            Error::BadRequest(
                "unsupported image format; use JPEG, PNG, WebP, AVIF, or GIF".to_string(),
            )
        })?;

        about_me_service
            .add_profile_picture(id, file_name, Some(mime.to_string()), bytes.into())
            .await?;
        Ok(())
    }
}
