use std::io::{self, Write};

/// One HTTP response: a status and a JSON body.
///
/// The service has exactly one media type, so there is no content negotiation and no header map.
/// Anything a caller could vary here would be a promise the service does not keep. Every response
/// names the API version it was served under in `soma-api-version`, and the one optional header
/// is `Retry-After`, which a refusal that should be retried elsewhere carries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after_seconds: Option<u32>,
}

impl Response {
    #[must_use]
    pub const fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            body,
            retry_after_seconds: None,
        }
    }

    /// The same response, telling the caller it may retry after `seconds`.
    #[must_use]
    pub const fn with_retry_after(mut self, seconds: u32) -> Self {
        self.retry_after_seconds = Some(seconds);
        self
    }

    /// Writes the response as HTTP/1.1 and closes the exchange.
    ///
    /// The connection is always closed after one response. Keep-alive would require tracking
    /// per-connection framing state for no benefit at this size, and a client that pipelines
    /// against a server that mishandles it fails in ways that are hard to see.
    ///
    /// # Errors
    ///
    /// Returns the underlying write failure.
    pub fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        self.write_with_connection(writer, false)
    }

    /// Writes one response while leaving the connection available for another framed request.
    ///
    /// # Errors
    ///
    /// Returns the underlying write failure.
    pub fn write_keep_alive_to(&self, writer: &mut impl Write) -> io::Result<()> {
        self.write_with_connection(writer, true)
    }

    fn write_with_connection(&self, writer: &mut impl Write, keep_alive: bool) -> io::Result<()> {
        let mut response = Vec::with_capacity(160 + self.body.len());
        let connection = if keep_alive { "keep-alive" } else { "close" };
        write!(
            response,
            "HTTP/1.1 {} {}\r\n\
             content-type: application/json\r\n\
             content-length: {}\r\n\
             cache-control: no-store\r\n\
             connection: {connection}\r\n\
             {}: {}\r\n",
            self.status,
            reason(self.status),
            self.body.len(),
            crate::version::API_VERSION_HEADER,
            crate::version::API_VERSION,
        )?;
        if let Some(seconds) = self.retry_after_seconds {
            write!(response, "retry-after: {seconds}\r\n")?;
        }
        response.extend_from_slice(b"\r\n");
        response.extend_from_slice(&self.body);
        writer.write_all(&response)
    }
}

/// The reason phrase for each status this service emits.
///
/// Only the statuses the service actually produces are named. An unknown status falling back to
/// a generic phrase is preferable to a table that pretends to cover codes no route returns.
const fn reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}
