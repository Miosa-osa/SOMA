use crate::{Generation, InstanceId, OperationId};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Launch {
    operation_id: OperationId,
    instance_id: InstanceId,
    generation: Generation,
    ephemeral_writeback: bool,
    huge_pages: bool,
}

impl Launch {
    #[must_use]
    pub const fn new(
        operation_id: OperationId,
        instance_id: InstanceId,
        generation: Generation,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            generation,
            ephemeral_writeback: false,
            huge_pages: false,
        }
    }

    /// Opts into ephemeral writeback mode for the private overlay disk.
    #[must_use]
    pub const fn with_ephemeral_writeback(mut self, enabled: bool) -> Self {
        self.ephemeral_writeback = enabled;
        self
    }

    /// Whether the launch opted into ephemeral writeback mode for the private overlay.
    #[must_use]
    pub const fn ephemeral_writeback(&self) -> bool {
        self.ephemeral_writeback
    }

    /// Opts into transparent hugepages (`MADV_HUGEPAGE`) for guest RAM.
    #[must_use]
    pub const fn with_huge_pages(mut self, enabled: bool) -> Self {
        self.huge_pages = enabled;
        self
    }

    /// Whether the launch opted into transparent hugepages for guest RAM.
    #[must_use]
    pub const fn huge_pages(&self) -> bool {
        self.huge_pages
    }

    #[must_use]
    pub const fn operation_id(&self) -> OperationId {
        self.operation_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> InstanceId {
        self.instance_id
    }

    #[must_use]
    pub const fn generation(&self) -> &Generation {
        &self.generation
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stop {
    operation_id: OperationId,
    instance_id: InstanceId,
}

impl Stop {
    #[must_use]
    pub const fn new(operation_id: OperationId, instance_id: InstanceId) -> Self {
        Self {
            operation_id,
            instance_id,
        }
    }

    #[must_use]
    pub const fn operation_id(&self) -> OperationId {
        self.operation_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> InstanceId {
        self.instance_id
    }

    pub(crate) const fn into_ids(self) -> (OperationId, InstanceId) {
        (self.operation_id, self.instance_id)
    }
}
