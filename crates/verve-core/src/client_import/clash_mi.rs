//! Parser for Clash Mi (live directory / `*.backup.zip`).

use crate::error::CoreError;

use super::common::ReadContext;
use super::{ClientImportPlan, ImportClient};

pub(super) fn read_plan(
    client: ImportClient,
    _ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    Err(CoreError::InvalidInput(format!(
        "{} import is not implemented yet",
        client.display_name()
    )))
}
