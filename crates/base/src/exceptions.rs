//! The names Python gives the exceptions a failure is told by: "TimeoutError: no answer in time", as the Python core
//! writes an exception it caught (its type's __name__, then its words). Each crate that tells its failures so says
//! which of these each of them is; the names are written here alone.

/// A Python exception, by its class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    /// the models crate's: an API answered with an error
    ApiError,
    /// http.client's: what came back is not an HTTP status line
    BadStatusLine,
    BrokenPipeError,
    ConnectionAbortedError,
    /// websockets': the other end went without a closing frame
    ConnectionClosedError,
    ConnectionError,
    ConnectionRefusedError,
    ConnectionResetError,
    FileExistsError,
    FileNotFoundError,
    /// socket's: a host name not found
    Gaierror,
    /// urllib's: an error status
    HttpError,
    /// http.client's: the connection closed inside an answer
    IncompleteRead,
    InterruptedError,
    /// json's: what should be JSON is not
    JsonDecodeError,
    KeyError,
    /// http.client's: a status line or header past its length
    LineTooLong,
    NotImplementedError,
    OsError,
    OverflowError,
    PermissionError,
    /// http.client's: the connection closed before any answer
    RemoteDisconnected,
    RuntimeError,
    /// the kalino crate's providers: a settings file that cannot be read as it is
    SettingsError,
    TimeoutError,
    /// the planner crate's: a reply with neither an action nor words for the user
    UnusableReply,
    /// urllib's: a request that never reached the other end
    UrlError,
    ValueError,
    /// wave's: a recording that is not a WAVE file of the kind it can read
    WaveError,
}

impl Exception {
    /// The name of its class, as Python writes it.
    pub const fn name(self) -> &'static str {
        match self {
            Exception::ApiError => "APIError",
            Exception::BadStatusLine => "BadStatusLine",
            Exception::BrokenPipeError => "BrokenPipeError",
            Exception::ConnectionAbortedError => "ConnectionAbortedError",
            Exception::ConnectionClosedError => "ConnectionClosedError",
            Exception::ConnectionError => "ConnectionError",
            Exception::ConnectionRefusedError => "ConnectionRefusedError",
            Exception::ConnectionResetError => "ConnectionResetError",
            Exception::FileExistsError => "FileExistsError",
            Exception::FileNotFoundError => "FileNotFoundError",
            Exception::Gaierror => "gaierror",
            Exception::HttpError => "HTTPError",
            Exception::IncompleteRead => "IncompleteRead",
            Exception::InterruptedError => "InterruptedError",
            Exception::JsonDecodeError => "JSONDecodeError",
            Exception::KeyError => "KeyError",
            Exception::LineTooLong => "LineTooLong",
            Exception::NotImplementedError => "NotImplementedError",
            Exception::OsError => "OSError",
            Exception::OverflowError => "OverflowError",
            Exception::PermissionError => "PermissionError",
            Exception::RemoteDisconnected => "RemoteDisconnected",
            Exception::RuntimeError => "RuntimeError",
            Exception::SettingsError => "SettingsError",
            Exception::TimeoutError => "TimeoutError",
            Exception::UnusableReply => "UnusableReply",
            Exception::UrlError => "URLError",
            Exception::ValueError => "ValueError",
            Exception::WaveError => "Error",
        }
    }
}

impl std::fmt::Display for Exception {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.name())
    }
}
