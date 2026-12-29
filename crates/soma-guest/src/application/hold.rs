use crate::Error;

use super::frame::Reader;

/// What a host asks of the workload around a capture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HoldRequest {
    /// Stop every program of the workload until [`Self::Release`], and first write out what they
    /// have written if a time for that is given.
    Hold {
        /// How long the guest may take to write its files out; `None` leaves them as they are.
        flush_millis: Option<u32>,
    },
    /// Let the programs run on.
    Release,
}

/// Whether the programs of the workload stand still.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ProgramHold {
    /// Every program is stopped.
    Held = 0,
    /// The guest asked every program it found to stop, and could not see all of them stopped.
    Incomplete = 1,
    /// This guest's kernel offers no way to stop them.
    Unsupported = 2,
}

/// Whether the guest wrote its files to its disks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FlushOutcome {
    /// The request did not ask for it.
    NotRequested = 0,
    /// Everything written before the request is on the disks.
    Written = 1,
    /// The time ran out with something left to write.
    TimedOut = 2,
    /// A disk or a filesystem refused.
    Failed = 3,
}

/// The one answer to a [`HoldRequest`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HoldOutcome {
    /// Answers [`HoldRequest::Hold`].
    Hold {
        /// Whether the programs stand still.
        programs: ProgramHold,
        /// Whether the files were written.
        flush: FlushOutcome,
    },
    /// Answers [`HoldRequest::Release`]: nothing is held any more.
    Released {
        /// How long the programs stood still, as the guest measured it.
        held_millis: u32,
    },
}

const HOLD: u8 = 0;
const RELEASE: u8 = 1;

impl HoldRequest {
    pub(super) fn encode_body(self) -> Vec<u8> {
        match self {
            Self::Hold { flush_millis } => {
                let mut body = vec![HOLD, u8::from(flush_millis.is_some())];
                body.extend_from_slice(&flush_millis.unwrap_or(0).to_be_bytes());
                body
            }
            Self::Release => vec![RELEASE],
        }
    }

    pub(super) fn decode(body: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader::new(body);
        let request = match reader.u8()? {
            HOLD => {
                let flushes = reader.u8()?;
                let millis = reader.u32()?;
                Self::Hold {
                    flush_millis: match (flushes, millis) {
                        (0, 0) => None,
                        (1, millis) => Some(millis),
                        _ => return Err(Error::ApplicationMessageRejected),
                    },
                }
            }
            RELEASE => Self::Release,
            _ => return Err(Error::ApplicationMessageRejected),
        };
        reader.finish()?;
        Ok(request)
    }
}

impl HoldOutcome {
    pub(super) fn encode_body(self) -> Vec<u8> {
        match self {
            Self::Hold { programs, flush } => vec![HOLD, programs as u8, flush as u8],
            Self::Released { held_millis } => {
                let mut body = vec![RELEASE];
                body.extend_from_slice(&held_millis.to_be_bytes());
                body
            }
        }
    }

    pub(super) fn decode(body: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader::new(body);
        let outcome = match reader.u8()? {
            HOLD => Self::Hold {
                programs: match reader.u8()? {
                    0 => ProgramHold::Held,
                    1 => ProgramHold::Incomplete,
                    2 => ProgramHold::Unsupported,
                    _ => return Err(Error::ApplicationMessageRejected),
                },
                flush: match reader.u8()? {
                    0 => FlushOutcome::NotRequested,
                    1 => FlushOutcome::Written,
                    2 => FlushOutcome::TimedOut,
                    3 => FlushOutcome::Failed,
                    _ => return Err(Error::ApplicationMessageRejected),
                },
            },
            RELEASE => Self::Released {
                held_millis: reader.u32()?,
            },
            _ => return Err(Error::ApplicationMessageRejected),
        };
        reader.finish()?;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GuestMessage, HostMessage, OperationId};

    #[test]
    fn every_hold_message_survives_the_wire_and_no_other_bytes_are_one() {
        let operation = OperationId::new([7; 16]).expect("operation");
        for request in [
            HoldRequest::Hold { flush_millis: None },
            HoldRequest::Hold {
                flush_millis: Some(30_000),
            },
            HoldRequest::Release,
        ] {
            let message = HostMessage::Hold { operation, request };
            let encoded = message.encode().expect("encodes");
            assert_eq!(HostMessage::decode(&encoded), Ok(message));
        }
        for outcome in [
            HoldOutcome::Hold {
                programs: ProgramHold::Incomplete,
                flush: FlushOutcome::TimedOut,
            },
            HoldOutcome::Released { held_millis: 41 },
        ] {
            let message = GuestMessage::HoldOutcome { operation, outcome };
            let encoded = message.encode().expect("encodes");
            assert_eq!(GuestMessage::decode(&encoded), Ok(message));
        }
        for hostile in [
            &[][..],
            &[0, 0],
            &[0, 0, 0, 0, 0, 1],
            &[0, 2, 0, 0, 0, 0],
            &[1, 0],
            &[2],
        ] {
            assert!(HoldRequest::decode(hostile).is_err(), "{hostile:?}");
        }
        for hostile in [&[][..], &[0, 3, 0], &[0, 0, 4], &[0, 0, 0, 0], &[1, 0, 0]] {
            assert!(HoldOutcome::decode(hostile).is_err(), "{hostile:?}");
        }
    }
}
