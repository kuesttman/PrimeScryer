use async_graphql::{Context, ID, InputObject, Object, Result as GqlResult};
use scryer_application::missing_inventory::PriorityTarget;
use scryer_interface_core::missing_inventory::{
    MissingInventoryPriority, MissingMovieFileReviewReason,
};
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};

/// Canonical movie or episode whose editorial priority should change.
#[derive(InputObject)]
struct MissingInventoryPriorityTargetInput {
    /// Movie ID, or the ID of the title that owns the episode.
    title_id: ID,
    /// Episode ID. Omit this for a movie.
    episode_id: Option<ID>,
}

#[derive(Default)]
pub(super) struct MissingInventoryMutations;

#[Object]
impl MissingInventoryMutations {
    /// Set editorial priority for up to 100 movies or episodes. Returns the number changed.
    /// Changing a title's identification clears its priorities and keeps its copy decisions.
    async fn set_missing_inventory_priority(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Between 1 and 100 movie or episode targets.")] targets: Vec<
            MissingInventoryPriorityTargetInput,
        >,
        #[graphql(desc = "High to prioritize, or normal to clear the priority.")]
        priority: MissingInventoryPriority,
    ) -> GqlResult<i32> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let targets = targets
            .into_iter()
            .map(|target| PriorityTarget {
                title_id: target.title_id.0,
                episode_id: target.episode_id.map(|id| id.0),
            })
            .collect();
        app.set_missing_inventory_priority(
            &actor,
            targets,
            priority == MissingInventoryPriority::High,
        )
        .await
        .map_err(to_gql_error)
    }

    /// Save or clear an editorial decision on one movie copy. Returns whether it changed.
    /// A decision follows the same file ID on reassignment and applies to a live copy only when its size matches the recorded size.
    async fn set_missing_movie_file_review(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Movie that owns or owned the copy.")] title_id: ID,
        #[graphql(desc = "Canonical file ID of the copy.")] file_id: ID,
        #[graphql(
            desc = "Decision to save. Null clears the decision, even after catalog removal."
        )]
        reason: Option<MissingMovieFileReviewReason>,
    ) -> GqlResult<bool> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        app.set_missing_movie_file_review(&actor, &title_id.0, &file_id.0, reason.map(Into::into))
            .await
            .map_err(to_gql_error)
    }

    /// Set the library's medium profile for the improvement inventory.
    async fn set_missing_library_medium_profile(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Library whose medium profile is selected.")] library_id: ID,
        #[graphql(desc = "Key of an added profile in this library. Null clears the selection.")]
        profile_slot: Option<String>,
    ) -> GqlResult<bool> {
        app_from_ctx(ctx)?
            .set_missing_library_medium_profile(
                &actor_from_ctx(ctx)?,
                &library_id.0,
                profile_slot.as_deref(),
            )
            .await
            .map_err(to_gql_error)
    }
}
