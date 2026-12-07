//! Bounded IPC framing primitives corresponding to the target's hardened
//! single-instance protocol. Socket lifecycle and GUI dispatch are separate
//! integration work; this module is deliberately transport-independent.

use std::io;

pub const MAX_RECORD_BYTES: usize = 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ARGUMENTS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    RequestTooLarge,
    RecordTooLarge,
    TooManyArguments,
    InvalidControlByte,
    InvalidUtf8,
    MissingFinalNewline,
}

impl IpcError {
    pub fn as_io_error(&self) -> io::Error {
        let kind = match self {
            Self::RequestTooLarge | Self::RecordTooLarge | Self::TooManyArguments => io::ErrorKind::InvalidData,
            Self::InvalidControlByte | Self::InvalidUtf8 | Self::MissingFinalNewline => io::ErrorKind::InvalidInput,
        };
        io::Error::new(kind, format!("{self:?}"))
    }
}

/// Encode arguments as one UTF-8 argument per newline-delimited record.
/// The protocol rejects newline/control characters rather than ambiguously
/// splitting a path into several commands.
pub fn encode_arguments(arguments: &[String]) -> Result<Vec<u8>, IpcError> {
    if arguments.is_empty() {
        return Err(IpcError::InvalidControlByte);
    }
    if arguments.len() > MAX_ARGUMENTS {
        return Err(IpcError::TooManyArguments);
    }

    let mut output = Vec::new();
    for argument in arguments {
        if argument.is_empty() {
            return Err(IpcError::InvalidControlByte);
        }
        if argument.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(IpcError::InvalidControlByte);
        }
        if argument.len() > MAX_RECORD_BYTES {
            return Err(IpcError::RecordTooLarge);
        }
        output.extend_from_slice(argument.as_bytes());
        output.push(b'\n');
        if output.len() > MAX_REQUEST_BYTES {
            return Err(IpcError::RequestTooLarge);
        }
    }
    Ok(output)
}

pub fn decode_arguments(request: &[u8]) -> Result<Vec<String>, IpcError> {
    if request.len() > MAX_REQUEST_BYTES {
        return Err(IpcError::RequestTooLarge);
    }
    if request.is_empty() || request.last() != Some(&b'\n') {
        return Err(IpcError::MissingFinalNewline);
    }

    let mut arguments = Vec::new();
    let payload = &request[..request.len() - 1];
    for record in payload.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            return Err(IpcError::InvalidControlByte);
        }
        if record.len() > MAX_RECORD_BYTES {
            return Err(IpcError::RecordTooLarge);
        }
        if record.iter().any(|b| *b < 0x20 || *b == 0x7f) {
            return Err(IpcError::InvalidControlByte);
        }
        let value = std::str::from_utf8(record).map_err(|_| IpcError::InvalidUtf8)?;
        arguments.push(value.to_owned());
        if arguments.len() > MAX_ARGUMENTS {
            return Err(IpcError::TooManyArguments);
        }
    }
    Ok(arguments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_records() {
        let args = vec!["--new-win".to_owned(), "/home/test folder".to_owned()];
        let bytes = encode_arguments(&args).unwrap();
        assert_eq!(decode_arguments(&bytes).unwrap(), args);
    }

    #[test]
    fn rejects_unterminated_or_control_injected_requests() {
        assert_eq!(decode_arguments(b"--desktop"), Err(IpcError::MissingFinalNewline));
        assert_eq!(encode_arguments(&["bad\nargument".into()]), Err(IpcError::InvalidControlByte));
    }
}
