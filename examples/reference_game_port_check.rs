//! Check for a single challenge on the reference launcher's published loopback game port.
use std::{
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use icarus_bevy::experimental::handshake;
use serde_json::json;

const EPHEMERAL_LOOPBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
const GAME_PORT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 17777);
const TIMEOUT: Duration = Duration::from_secs(2);

fn main() -> Result<()> {
    ensure!(
        std::env::args_os().nth(1).is_none(),
        "the game-port check accepts no arguments"
    );
    ensure!(
        std::env::var("ICARUS_REFERENCE_GAME_PORT_CHECK").as_deref() == Ok("1"),
        "invoke through the approved reference launcher"
    );

    let socket = UdpSocket::bind(EPHEMERAL_LOOPBACK)?;
    socket.connect(GAME_PORT)?;
    let local_port = check_challenge(&socket)?;
    println!(
        "{}",
        json!({"event": "game_port_challenge", "local_port": local_port})
    );
    Ok(())
}

fn check_challenge(socket: &UdpSocket) -> Result<u16> {
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let local_port = socket.local_addr()?.port();
    let request = handshake::initial_request();
    ensure!(
        socket.send(&request)? == request.len(),
        "incomplete initial request send"
    );

    // Leave one byte beyond the 29-byte frame so a truncated oversized datagram
    // cannot pass the codec's exact length check.
    let mut response = [0; 30];
    let size = socket
        .recv(&mut response)
        .context("receive game-port challenge")?;
    let challenge = handshake::decode(&response[..size]).context("invalid game-port frame")?;
    ensure!(
        !challenge.restart && challenge.timestamp > 0.0,
        "response is not a normal game-port challenge"
    );
    Ok(local_port)
}

#[cfg(test)]
mod tests {
    use std::{io::ErrorKind, thread};

    use super::*;

    // Authored wire fixture with timestamp 1.25, selector one and bytes 160..=179
    // in the cookie field.
    const CHALLENGE: [u8; 29] = [
        0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0xa0, 0xff, 0x01, 0x0d, 0x15, 0x1d, 0x25, 0x2d, 0x35,
        0x3d, 0x45, 0x4d, 0x55, 0x5d, 0x65, 0x6d, 0x75, 0x7d, 0x85, 0x8d, 0x95, 0x9d, 0x0d,
    ];

    fn exchange(response: &[u8]) -> (Result<u16>, u16) {
        let server = UdpSocket::bind(EPHEMERAL_LOOPBACK).unwrap();
        server.set_read_timeout(Some(TIMEOUT)).unwrap();
        let client = UdpSocket::bind(EPHEMERAL_LOOPBACK).unwrap();
        client.connect(server.local_addr().unwrap()).unwrap();

        let (result, source_port) = thread::scope(|scope| {
            let mock = scope.spawn(|| {
                let mut initial = [0; 30];
                let (size, source) = server.recv_from(&mut initial).unwrap();
                let mut expected = [0; 29];
                expected[0] = 0x01;
                expected[28] = 0x08;
                assert_eq!(initial[..size], expected);
                assert_eq!(server.send_to(response, source).unwrap(), response.len());
                source.port()
            });
            let result = check_challenge(&client);
            (result, mock.join().unwrap())
        });

        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.recv_from(&mut [0; 30]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        (result, source_port)
    }

    #[test]
    fn accepts_one_normal_challenge_without_replying() {
        let (result, source_port) = exchange(&CHALLENGE);
        assert_ne!(source_port, 0);
        assert_eq!(result.unwrap(), source_port);
    }

    #[test]
    fn rejects_other_handshake_kinds() {
        let mut acknowledgement = CHALLENGE;
        acknowledgement[6..=8].copy_from_slice(&[0x80, 0xff, 0x05]);
        assert!(exchange(&acknowledgement).0.is_err());

        let mut restart = CHALLENGE;
        restart[0] |= 0x02;
        assert!(exchange(&restart).0.is_err());
        assert!(exchange(&[0x07]).0.is_err());
        assert!(exchange(&handshake::initial_request()).0.is_err());
    }

    #[test]
    fn rejects_malformed_and_short_frames() {
        let mut bad_padding = CHALLENGE;
        bad_padding[28] |= 0x10;
        assert!(exchange(&bad_padding).0.is_err());
        assert!(exchange(&CHALLENGE[..28]).0.is_err());
    }

    #[test]
    fn rejects_oversized_datagrams_with_a_valid_prefix() {
        assert!(exchange(&[CHALLENGE.as_slice(), &[0]].concat()).0.is_err());
        assert!(
            exchange(&[CHALLENGE.as_slice(), &[0; 1000]].concat())
                .0
                .is_err()
        );
    }
}
