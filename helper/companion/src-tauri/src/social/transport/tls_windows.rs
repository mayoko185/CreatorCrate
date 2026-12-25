//! TLS from Schannel, the implementation in Windows. It verifies certificates itself, with the
//! certificate authorities that the user's Windows trusts.

use std::cell::Cell;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ptr;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CERT_E_CN_NO_MATCH, CERT_E_EXPIRED, CERT_E_REVOKED, CERT_E_UNTRUSTEDROOT, CERT_E_WRONG_USAGE,
    CRYPT_E_REVOKED, SEC_E_CERT_EXPIRED, SEC_E_CERT_UNKNOWN, SEC_E_INCOMPLETE_MESSAGE, SEC_E_OK,
    SEC_E_UNTRUSTED_ROOT, SEC_E_WRONG_PRINCIPAL, SEC_I_CONTEXT_EXPIRED, SEC_I_CONTINUE_NEEDED,
    SEC_I_RENEGOTIATE, TRUST_E_CERT_SIGNATURE,
};
use windows::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, DecryptMessage, DeleteSecurityContext, EncryptMessage,
    FreeContextBuffer, FreeCredentialsHandle, ISC_REQ_ALLOCATE_MEMORY, ISC_REQ_CONFIDENTIALITY,
    ISC_REQ_EXTENDED_ERROR, ISC_REQ_REPLAY_DETECT, ISC_REQ_SEQUENCE_DETECT, ISC_REQ_STREAM,
    InitializeSecurityContextW, QueryContextAttributesW, SCH_CRED_AUTO_CRED_VALIDATION,
    SCH_CRED_NO_DEFAULT_CREDS, SCH_CREDENTIALS, SCH_CREDENTIALS_VERSION, SCH_USE_STRONG_CRYPTO,
    SECBUFFER_DATA, SECBUFFER_EMPTY, SECBUFFER_EXTRA, SECBUFFER_STREAM_HEADER,
    SECBUFFER_STREAM_TRAILER, SECBUFFER_TOKEN, SECBUFFER_VERSION, SECPKG_ATTR_STREAM_SIZES,
    SECPKG_CRED_OUTBOUND, SecBuffer, SecBufferDesc, SecPkgContext_StreamSizes, UNISP_NAME_W,
};
use windows::Win32::Security::Credentials::SecHandle;
use windows::core::{HRESULT, HSTRING, PCWSTR};

use super::Stream;

/// More than any handshake or record needs.
const MAX_ENCRYPTED: usize = 256 * 1024;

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

struct Credentials(SecHandle);

impl Drop for Credentials {
    fn drop(&mut self) {
        let _ = unsafe { FreeCredentialsHandle(&self.0) };
    }
}

struct Context(SecHandle);

impl Drop for Context {
    fn drop(&mut self) {
        let _ = unsafe { DeleteSecurityContext(&self.0) };
    }
}

pub struct Tls {
    socket: TcpStream,
    host: HSTRING,
    context: Option<Context>,
    credentials: Credentials,
    sizes: SecPkgContext_StreamSizes,
    /// Received, but not decrypted yet.
    encrypted: Vec<u8>,
    /// Decrypted, but not read yet.
    plain: Vec<u8>,
    /// The server has said that nothing follows.
    ended: bool,
    until: Cell<Instant>,
}

/// `host` is what the certificate has to be for.
pub fn connect(
    socket: TcpStream,
    host: &str,
    limit: Duration,
    accepted: Accepted,
) -> Result<Tls, Refused> {
    let mut tls = Tls {
        socket,
        host: host.into(),
        context: None,
        credentials: credentials(&accepted).map_err(|_| Refused::Connection)?,
        sizes: SecPkgContext_StreamSizes::default(),
        encrypted: Vec::new(),
        plain: Vec::new(),
        ended: false,
        until: Cell::new(Instant::now() + limit),
    };
    tls.shake_hands()?;
    let context = tls.context.as_ref().ok_or(Refused::Connection)?;
    verify(context, &accepted)?;
    let mut sizes = SecPkgContext_StreamSizes::default();
    unsafe {
        QueryContextAttributesW(&context.0, SECPKG_ATTR_STREAM_SIZES, (&raw mut sizes).cast())
    }
    .map_err(|_| Refused::Connection)?;
    tls.sizes = sizes;
    Ok(tls)
}

fn credentials(accepted: &Accepted) -> windows::core::Result<Credentials> {
    let mut options = SCH_CREDENTIALS {
        dwVersion: SCH_CREDENTIALS_VERSION,
        // Never offers a certificate of the user.
        dwFlags: (validation(accepted) | SCH_CRED_NO_DEFAULT_CREDS | SCH_USE_STRONG_CRYPTO).0,
        ..Default::default()
    };
    let mut handle = SecHandle::default();
    unsafe {
        AcquireCredentialsHandleW(
            PCWSTR::null(),
            UNISP_NAME_W,
            SECPKG_CRED_OUTBOUND,
            None,
            Some((&raw mut options).cast_const().cast()),
            None,
            None,
            &mut handle,
            None,
        )?;
    }
    Ok(Credentials(handle))
}

type Flags = windows::Win32::Security::Authentication::Identity::SCHANNEL_CRED_FLAGS;

/// Schannel verifies the certificate chain and the host name before the handshake succeeds.
#[cfg(not(test))]
fn validation(_: &Accepted) -> Flags {
    SCH_CRED_AUTO_CRED_VALIDATION
}

#[cfg(not(test))]
fn verify(_: &Context, _: &Accepted) -> Result<(), Refused> {
    Ok(())
}

#[cfg(test)]
fn validation(accepted: &Accepted) -> Flags {
    use windows::Win32::Security::Authentication::Identity::SCH_CRED_MANUAL_CRED_VALIDATION;

    match accepted.only {
        Some(_) => SCH_CRED_MANUAL_CRED_VALIDATION,
        None => SCH_CRED_AUTO_CRED_VALIDATION,
    }
}

#[cfg(test)]
fn verify(context: &Context, accepted: &Accepted) -> Result<(), Refused> {
    use windows::Win32::Security::Authentication::Identity::SECPKG_ATTR_REMOTE_CERT_CONTEXT;
    use windows::Win32::Security::Cryptography::{CERT_CONTEXT, CertFreeCertificateContext};

    let Some(only) = &accepted.only else {
        return Ok(());
    };
    let mut certificate: *const CERT_CONTEXT = ptr::null();
    let matches = unsafe {
        QueryContextAttributesW(
            &context.0,
            SECPKG_ATTR_REMOTE_CERT_CONTEXT,
            (&raw mut certificate).cast(),
        )
        .map_err(|_| Refused::Certificate)?;
        let (data, length) = ((*certificate).pbCertEncoded, (*certificate).cbCertEncoded);
        let matches = std::slice::from_raw_parts(data, length as usize) == only.as_slice();
        let _ = CertFreeCertificateContext(Some(certificate));
        matches
    };
    if matches { Ok(()) } else { Err(Refused::Certificate) }
}

fn buffer(kind: u32, data: *mut c_void, length: usize) -> SecBuffer {
    SecBuffer {
        cbBuffer: length as u32,
        BufferType: kind,
        pvBuffer: data,
    }
}

fn describe(buffers: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc {
        ulVersion: SECBUFFER_VERSION,
        cBuffers: buffers.len() as u32,
        pBuffers: buffers.as_mut_ptr(),
    }
}

fn refusal(result: HRESULT) -> Refused {
    match result {
        SEC_E_UNTRUSTED_ROOT
        | SEC_E_WRONG_PRINCIPAL
        | SEC_E_CERT_EXPIRED
        | SEC_E_CERT_UNKNOWN
        | CERT_E_CN_NO_MATCH
        | CERT_E_EXPIRED
        | CERT_E_REVOKED
        | CERT_E_UNTRUSTEDROOT
        | CERT_E_WRONG_USAGE
        | CRYPT_E_REVOKED
        | TRUST_E_CERT_SIGNATURE => Refused::Certificate,
        _ => Refused::Connection,
    }
}

impl Tls {
    /// Continues with what is in `encrypted`. TLS 1.3 also sends such messages later on, for
    /// example to change the keys.
    fn shake_hands(&mut self) -> Result<(), Refused> {
        let flags = ISC_REQ_ALLOCATE_MEMORY
            | ISC_REQ_CONFIDENTIALITY
            | ISC_REQ_EXTENDED_ERROR
            | ISC_REQ_REPLAY_DETECT
            | ISC_REQ_SEQUENCE_DETECT
            | ISC_REQ_STREAM;
        loop {
            let started = self.context.is_some();
            if started && self.encrypted.is_empty() {
                self.receive().map_err(|_| Refused::Connection)?;
            }
            let mut input = [
                buffer(SECBUFFER_TOKEN, self.encrypted.as_mut_ptr().cast(), self.encrypted.len()),
                buffer(SECBUFFER_EMPTY, ptr::null_mut(), 0),
            ];
            let input_list = describe(&mut input);
            let mut output = [buffer(SECBUFFER_TOKEN, ptr::null_mut(), 0)];
            let mut output_list = describe(&mut output);
            let mut handle = SecHandle::default();
            let mut attributes = 0;
            let result = unsafe {
                InitializeSecurityContextW(
                    Some(&self.credentials.0),
                    self.context.as_ref().map(|context| &raw const context.0),
                    Some(self.host.as_ptr()),
                    flags,
                    0,
                    0,
                    started.then_some(&raw const input_list),
                    0,
                    (!started).then_some(&raw mut handle),
                    Some(&mut output_list),
                    &mut attributes,
                    None,
                )
            };
            let answer = take_allocated(&output[0]);
            if result == SEC_E_INCOMPLETE_MESSAGE {
                self.receive().map_err(|_| Refused::Connection)?;
                continue;
            }
            if !started && result.is_ok() {
                self.context = Some(Context(handle));
            }
            // After an error this may be an alert that tells the server.
            let sent = match answer.is_empty() {
                true => Ok(()),
                false => self.limit().and_then(|()| (&self.socket).write_all(&answer)),
            };
            if result != SEC_E_OK && result != SEC_I_CONTINUE_NEEDED {
                return Err(refusal(result));
            }
            sent.map_err(|_| Refused::Connection)?;
            if started {
                self.keep_extra(&input);
            }
            if result == SEC_E_OK {
                return Ok(());
            }
        }
    }

    /// Drops everything from `encrypted` but what Schannel didn't use.
    fn keep_extra(&mut self, buffers: &[SecBuffer]) {
        let extra = buffers.iter().find(|it| it.BufferType == SECBUFFER_EXTRA);
        let length = extra.map_or(0, |it| it.cbBuffer as usize);
        let used = self.encrypted.len().saturating_sub(length);
        self.encrypted.drain(..used);
    }

    /// Adds to `encrypted`. The end of the connection is an error here.
    fn receive(&mut self) -> io::Result<()> {
        if self.encrypted.len() > MAX_ENCRYPTED {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.limit()?;
        let mut piece = [0; 16 * 1024];
        let received = self.socket.read(&mut piece)?;
        if received == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.encrypted.extend_from_slice(&piece[..received]);
        Ok(())
    }

    /// Several transfers in one call share its time.
    fn limit(&self) -> io::Result<()> {
        self.socket.set_limit(super::remaining(self.until.get())?)
    }

    /// Decrypts the next record into `plain`.
    fn decrypt(&mut self) -> io::Result<()> {
        if self.encrypted.is_empty() {
            self.receive()?;
        }
        let context = self.context.as_ref().ok_or(io::ErrorKind::NotConnected)?;
        let empty = buffer(SECBUFFER_EMPTY, ptr::null_mut(), 0);
        let mut buffers = [
            buffer(SECBUFFER_DATA, self.encrypted.as_mut_ptr().cast(), self.encrypted.len()),
            empty,
            empty,
            empty,
        ];
        let list = describe(&mut buffers);
        let result = unsafe { DecryptMessage(&context.0, &list, 0, None) };
        if result == SEC_E_INCOMPLETE_MESSAGE {
            return self.receive();
        }
        if result == SEC_I_CONTEXT_EXPIRED {
            self.ended = true;
            return Ok(());
        }
        if result != SEC_E_OK && result != SEC_I_RENEGOTIATE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // The first buffer describes the header now.
        for found in buffers.iter().filter(|it| it.BufferType == SECBUFFER_DATA) {
            if found.cbBuffer > 0 {
                // Decrypted in place, so this points into `encrypted`.
                let data = unsafe {
                    std::slice::from_raw_parts(found.pvBuffer.cast::<u8>(), found.cbBuffer as usize)
                };
                self.plain.extend_from_slice(data);
            }
        }
        self.keep_extra(&buffers);
        if result == SEC_I_RENEGOTIATE {
            // Only TLS 1.2 asks without a message, to start over. No server needs that here.
            if self.encrypted.is_empty() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.shake_hands().map_err(|_| io::ErrorKind::InvalidData)?;
        }
        Ok(())
    }
}

/// Copies a buffer that Schannel allocated, and frees it.
fn take_allocated(output: &SecBuffer) -> Vec<u8> {
    if output.pvBuffer.is_null() {
        return Vec::new();
    }
    unsafe {
        let data = std::slice::from_raw_parts(output.pvBuffer.cast::<u8>(), output.cbBuffer as usize);
        let copy = data.to_vec();
        let _ = FreeContextBuffer(output.pvBuffer);
        copy
    }
}

impl Stream for Tls {
    fn set_limit(&self, limit: Duration) -> io::Result<()> {
        self.until.set(Instant::now() + limit);
        Ok(())
    }
}

impl Read for Tls {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        while self.plain.is_empty() && !self.ended {
            self.decrypt()?;
        }
        let length = target.len().min(self.plain.len());
        target[..length].copy_from_slice(&self.plain[..length]);
        self.plain.drain(..length);
        Ok(length)
    }
}

impl Write for Tls {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let context = self.context.as_ref().ok_or(io::ErrorKind::NotConnected)?;
        let (header, trailer) = (self.sizes.cbHeader as usize, self.sizes.cbTrailer as usize);
        let length = data.len().min(self.sizes.cbMaximumMessage as usize);
        if length == 0 {
            return Ok(0);
        }
        let mut record = vec![0; header + length + trailer];
        record[header..header + length].copy_from_slice(&data[..length]);
        let start = record.as_mut_ptr();
        let mut buffers = unsafe {
            [
                buffer(SECBUFFER_STREAM_HEADER, start.cast(), header),
                buffer(SECBUFFER_DATA, start.add(header).cast(), length),
                buffer(SECBUFFER_STREAM_TRAILER, start.add(header + length).cast(), trailer),
                buffer(SECBUFFER_EMPTY, ptr::null_mut(), 0),
            ]
        };
        let list = describe(&mut buffers);
        if unsafe { EncryptMessage(&context.0, 0, &list, 0) } != SEC_E_OK {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // The trailer may be shorter than announced.
        let size: usize = buffers[..3].iter().map(|it| it.cbBuffer as usize).sum();
        self.limit()?;
        (&self.socket).write_all(&record[..size])?;
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
