use crate::{
    json,
    persistence::{FlashStorage, Journal, RecordLocation},
    Error, Result, SdInput, Snapshot,
};
use raylar_rpc_service::Registry;

/// Service-owned/caller-composed, non-mutating whole-configuration validation.
pub trait Validator {
    fn validate(&self, snapshot: &Snapshot) -> Result<()>;
}
impl<F: Fn(&Snapshot) -> Result<()>> Validator for F {
    fn validate(&self, snapshot: &Snapshot) -> Result<()> {
        self(snapshot)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    SdCard,
    Flash,
    Defaults,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persistence {
    NotRequested,
    Unchanged { generation: u64 },
    Committed { generation: u64 },
}

#[derive(Clone, Debug)]
pub struct Report {
    /// Exact record actually applied, including rollback after a failed update.
    pub record: Option<RecordLocation>,
    pub source: Source,
    pub snapshot: Snapshot,
    pub persistence: Persistence,
    pub sd_error: Option<Error>,
    pub flash_error: Option<Error>,
}

pub struct ConfigurationManager {
    defaults: Snapshot,
}
impl ConfigurationManager {
    pub fn new(defaults: Snapshot) -> Self {
        Self { defaults }
    }
    pub fn defaults(&self) -> &Snapshot {
        &self.defaults
    }

    // Keep the parser's scratch separate from restoration and persistence.
    #[inline(never)]
    pub fn resolve<C: ?Sized>(
        &self,
        bytes: &[u8],
        registry: &Registry<'_, C>,
        validator: &impl Validator,
    ) -> Result<Snapshot> {
        let snapshot = json::parse(bytes, &self.defaults, registry)?;
        snapshot.plan(registry)?;
        validator.validate(&snapshot)?;
        // Reject oversized complete snapshots before applying any RPC setter.
        snapshot.encode().map_err(Error::Persistence)?;
        Ok(snapshot)
    }

    // Record buffers and decoded snapshots are needed only during recovery.
    // Do not reserve their stack space while parsing an SD candidate as well.
    #[inline(never)]
    fn restore<C: ?Sized, F: FlashStorage>(
        registry: &Registry<'_, C>,
        validator: &impl Validator,
        journal: &mut Journal<F>,
    ) -> Result<Option<(Snapshot, RecordLocation)>> {
        let Some(record) = journal.latest().map_err(Error::Persistence)? else {
            return Ok(None);
        };
        let location = record.location();
        let snapshot = Snapshot::decode(&record.payload, registry).map_err(Error::Persistence)?;
        validator
            .validate(&snapshot)
            .map_err(|_| Error::Persistence(crate::persistence::Error::Incompatible))?;
        Ok(Some((snapshot, location)))
    }

    // RPC plan, serialized payload and journal write scratch are transient;
    // keeping them in this frame bounds the stack of every other boot phase.
    #[inline(never)]
    fn apply_and_persist<C: ?Sized, F: FlashStorage>(
        snapshot: &Snapshot,
        registry: &Registry<'_, C>,
        context: &mut C,
        journal: &mut Journal<F>,
    ) -> Result<(RecordLocation, bool)> {
        snapshot.plan(registry)?.execute(context)?;
        let payload = snapshot.encode().map_err(Error::Persistence)?;
        journal.persist_record(&payload).map_err(Error::Persistence)
    }

    pub fn boot<C: ?Sized, F: FlashStorage>(
        &self,
        sd: SdInput<'_>,
        registry: &Registry<'_, C>,
        context: &mut C,
        validator: &impl Validator,
        journal: &mut Journal<F>,
    ) -> Result<Report> {
        self.defaults.plan(registry)?;
        validator.validate(&self.defaults)?;
        let mut flash_error = None;
        // Read/validate flash before applying an SD candidate so rollback never
        // depends on an interrupted new flash write or on partially changed state.
        let saved = match Self::restore(registry, validator, journal) {
            Ok(saved) => saved,
            Err(error) => {
                flash_error = Some(error);
                None
            }
        };
        let mut sd_error = None;
        let proposed = match sd {
            SdInput::Missing => None,
            SdInput::Failed(error) => {
                sd_error = Some(error);
                None
            }
            SdInput::File(bytes) => match self.resolve(bytes, registry, validator) {
                Ok(snapshot) => Some(snapshot),
                Err(error) => {
                    sd_error = Some(error);
                    None
                }
            },
        };
        if let Some(snapshot) = proposed {
            match Self::apply_and_persist(&snapshot, registry, context, journal) {
                Ok((record, changed)) => {
                    let generation = record.generation;
                    return Ok(Report {
                        record: Some(record),
                        source: Source::SdCard,
                        snapshot,
                        persistence: if changed {
                            Persistence::Committed { generation }
                        } else {
                            Persistence::Unchanged { generation }
                        },
                        sd_error,
                        flash_error,
                    });
                }
                Err(error) => sd_error = Some(error),
            }
        }
        if let Some((snapshot, record)) = saved {
            match snapshot.plan(registry)?.execute(context) {
                Ok(()) => {
                    return Ok(Report {
                        record: Some(record),
                        source: Source::Flash,
                        snapshot,
                        persistence: Persistence::NotRequested,
                        sd_error,
                        flash_error,
                    })
                }
                Err(error) => flash_error = Some(error),
            }
        }
        let plan = self.defaults.plan(registry)?;
        if plan.execute(context).is_err() {
            let _ = plan.quiesce(context);
            return Err(Error::RecoveryFailed);
        }
        Ok(Report {
            record: None,
            source: Source::Defaults,
            snapshot: self.defaults.clone(),
            persistence: Persistence::NotRequested,
            sd_error,
            flash_error,
        })
    }
}
