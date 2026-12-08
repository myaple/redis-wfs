//! OWS exception reports.

use crate::request::Version;
use crate::xml::escape_into;

/// OWS / WFS exception codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionCode {
    MissingParameterValue,
    InvalidParameterValue,
    OperationNotSupported,
    OptionNotSupported,
    VersionNegotiationFailed,
    OperationParsingFailed,
    OperationProcessingFailed,
    NotFound,
    NoApplicableCode,
}

impl ExceptionCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExceptionCode::MissingParameterValue => "MissingParameterValue",
            ExceptionCode::InvalidParameterValue => "InvalidParameterValue",
            ExceptionCode::OperationNotSupported => "OperationNotSupported",
            ExceptionCode::OptionNotSupported => "OptionNotSupported",
            ExceptionCode::VersionNegotiationFailed => "VersionNegotiationFailed",
            ExceptionCode::OperationParsingFailed => "OperationParsingFailed",
            ExceptionCode::OperationProcessingFailed => "OperationProcessingFailed",
            ExceptionCode::NotFound => "NotFound",
            ExceptionCode::NoApplicableCode => "NoApplicableCode",
        }
    }

    /// HTTP status per OWS 1.1 / WFS 2.0 (Table 3).
    pub fn http_status(self) -> u16 {
        match self {
            ExceptionCode::OperationNotSupported | ExceptionCode::OptionNotSupported => 501,
            ExceptionCode::OperationProcessingFailed => 403,
            ExceptionCode::NotFound => 404,
            ExceptionCode::NoApplicableCode => 500,
            _ => 400,
        }
    }
}

/// A protocol error to be rendered as an `ows:ExceptionReport`.
#[derive(Debug, Clone)]
pub struct WfsError {
    pub code: ExceptionCode,
    pub locator: Option<String>,
    pub message: String,
}

impl WfsError {
    pub fn new(code: ExceptionCode, locator: Option<&str>, message: impl Into<String>) -> Self {
        WfsError {
            code,
            locator: locator.map(str::to_string),
            message: message.into(),
        }
    }
    pub fn missing(param: &str) -> Self {
        Self::new(
            ExceptionCode::MissingParameterValue,
            Some(param),
            format!("missing parameter '{param}'"),
        )
    }
    pub fn invalid(param: &str, message: impl Into<String>) -> Self {
        Self::new(ExceptionCode::InvalidParameterValue, Some(param), message)
    }
    pub fn parsing(message: impl Into<String>) -> Self {
        Self::new(ExceptionCode::OperationParsingFailed, None, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ExceptionCode::NoApplicableCode, None, message)
    }

    /// Render the exception report for `version`.
    pub fn to_xml(&self, version: Version) -> String {
        let (ns, ver) = match version {
            Version::V110 => ("http://www.opengis.net/ows", "1.0.0"),
            Version::V200 => ("http://www.opengis.net/ows/1.1", "2.0.0"),
        };
        let schema = match version {
            Version::V110 => {
                "http://www.opengis.net/ows http://schemas.opengis.net/ows/1.0.0/owsExceptionReport.xsd"
            }
            Version::V200 => {
                "http://www.opengis.net/ows/1.1 http://schemas.opengis.net/ows/1.1.0/owsExceptionReport.xsd"
            }
        };
        let mut s = String::with_capacity(512);
        s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        s.push_str(&format!(
            "<ows:ExceptionReport xmlns:ows=\"{ns}\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"{schema}\" version=\"{ver}\" xml:lang=\"en\">"
        ));
        s.push_str("<ows:Exception exceptionCode=\"");
        s.push_str(self.code.as_str());
        s.push('"');
        if let Some(l) = &self.locator {
            s.push_str(" locator=\"");
            escape_into(&mut s, l);
            s.push('"');
        }
        s.push_str("><ows:ExceptionText>");
        escape_into(&mut s, &self.message);
        s.push_str("</ows:ExceptionText></ows:Exception></ows:ExceptionReport>\n");
        s
    }
}

impl std::fmt::Display for WfsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl From<wfs_core::StoreError> for WfsError {
    fn from(e: wfs_core::StoreError) -> Self {
        use wfs_core::StoreError as E;
        match &e {
            E::UnknownType(t) => {
                WfsError::invalid("typeNames", format!("unknown feature type '{t}'"))
            }
            E::UnknownProperty(_) | E::InvalidLiteral { .. } => {
                WfsError::invalid("filter", e.to_string())
            }
            E::Unsupported(_) => WfsError::new(
                ExceptionCode::OperationProcessingFailed,
                None,
                e.to_string(),
            ),
            E::Backend(_) | E::Decode(_) => WfsError::internal(e.to_string()),
        }
    }
}
