//! TLS from GIO, which WebKitGTK uses too. It trusts the certificate authorities of the system.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::OwnedFd;
use std::time::Duration;

use gtk::gio::prelude::*;
use gtk::{gio, glib};

use super::Stream;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It isn't valid, isn't trusted or belongs to another host.
    Certificate,
    Connection,
}

pub struct Accepted {
    /// The only certificate to accept, instead of asking the system.
    #[cfg(test)]
    pub only: Option<Vec<u8>>,
}

pub struct Tls {
    socket: gio::Socket,
    connection: gio::TlsClientConnection,
}

/// `host` is what the certificate has to be for.
pub fn connect(
    socket: TcpStream,
    host: &str,
    limit: Duration,
    accepted: Accepted,
) -> Result<Tls, Refused> {
    let port = socket.peer_addr().map_err(|_| Refused::Connection)?.port();
    let connected = || {
        let socket = gio::Socket::from_fd(OwnedFd::from(socket))?;
        socket.set_timeout(seconds(limit));
        let base = socket.connection_factory_create_connection();
        // Only the identity. The connection exists already.
        let identity = gio::NetworkAddress::new(host, port);
        let connection = gio::TlsClientConnection::new(&base, Some(&identity))?;
        accept(&connection, accepted);
        connection.handshake(gio::Cancellable::NONE)?;
        Ok(Tls { socket, connection })
    };
    connected().map_err(|error: glib::Error| {
        if error.matches(gio::TlsError::BadCertificate) {
            Refused::Certificate
        } else {
            Refused::Connection
        }
    })
}

/// Without a handler GIO refuses every certificate that it can't verify.
#[cfg(not(test))]
fn accept(_: &gio::TlsClientConnection, _: Accepted) {}

#[cfg(test)]
fn accept(connection: &gio::TlsClientConnection, accepted: Accepted) {
    if let Some(only) = accepted.only {
        connection.connect_accept_certificate(move |_, certificate, _| {
            certificate.certificate().is_some_and(|der| der.as_ref() == only.as_slice())
        });
    }
}

/// GIO knows whole seconds only, and zero means no limit.
fn seconds(limit: Duration) -> u32 {
    u32::try_from(limit.as_secs()).unwrap_or(u32::MAX).max(1)
}

fn failed(error: glib::Error) -> io::Error {
    let kind = error.kind::<gio::IOErrorEnum>();
    kind.map_or(io::ErrorKind::Other, io::ErrorKind::from).into()
}

impl Stream for Tls {
    fn set_limit(&self, limit: Duration) -> io::Result<()> {
        self.socket.set_timeout(seconds(limit));
        Ok(())
    }
}

impl Read for Tls {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let input = self.connection.input_stream();
        input.read(buffer, gio::Cancellable::NONE).map_err(failed)
    }
}

impl Write for Tls {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let output = self.connection.output_stream();
        let written = output.write(buffer, gio::Cancellable::NONE).map_err(failed)?;
        Ok(usize::try_from(written).unwrap_or_default())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.connection.output_stream().flush(gio::Cancellable::NONE).map_err(failed)
    }
}
