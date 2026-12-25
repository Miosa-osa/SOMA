//! The guest stand-in's UDP datagrams.

use std::{
    net::Ipv4Addr,
    time::{Duration, Instant},
};

use super::Guest;
use crate::live::codec::transport_checksum;

impl Guest {
    /// Sends one datagram and waits for nothing.
    pub fn udp_send(&mut self, destination: Ipv4Addr, source_port: u16, port: u16) {
        let payload = b"soma-netd-dns-probe";
        let length = (8 + payload.len()) as u16;
        let mut udp = Vec::with_capacity(8 + payload.len());
        udp.extend_from_slice(&source_port.to_be_bytes());
        udp.extend_from_slice(&port.to_be_bytes());
        udp.extend_from_slice(&length.to_be_bytes());
        udp.extend_from_slice(&[0, 0]);
        udp.extend_from_slice(payload);
        let sum = transport_checksum(self.ip, destination, 17, &udp);
        udp[6..8].copy_from_slice(&sum.to_be_bytes());
        self.send_ip(destination, 17, &udp);
    }

    pub fn udp_probe(
        &mut self,
        destination: Ipv4Addr,
        port: u16,
        timeout: Duration,
    ) -> Option<Vec<u8>> {
        let source_port = 50_000 + self.next_sequence();
        self.udp_send(destination, source_port, port);
        let deadline = Instant::now() + timeout;
        while let Some(frame) = self.recv_until(deadline) {
            if let Some((source, protocol, payload)) = self.ip_payload(&frame)
                && source == destination
                && protocol == 17
                && payload.len() >= 8
                && u16::from_be_bytes([payload[0], payload[1]]) == port
                && u16::from_be_bytes([payload[2], payload[3]]) == source_port
            {
                return Some(payload[8..].to_vec());
            }
        }
        None
    }
}
