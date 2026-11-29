// Frame actual UDP payloads on an authenticated byte stream without losing
// packet boundaries or interpreting an empty datagram as stream closure.
use std::io::{self, Read, Write};

pub const MAX_DATAGRAM: usize = 65_507;

pub fn send(stream: &mut impl Write, packet: &[u8]) -> io::Result<()> {
    if packet.len() > MAX_DATAGRAM {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "UDP datagram exceeds its IPv4 limit",
        ));
    }
    stream.write_all(&(packet.len() as u16).to_be_bytes())?;
    stream.write_all(packet)
}

pub fn receive(stream: &mut impl Read, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    let mut header = [0u8; 2];
    loop {
        match stream.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    stream.read_exact(&mut header[1..])?;
    let size = u16::from_be_bytes(header) as usize;
    if size > MAX_DATAGRAM || size > buffer.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native UDP frame size",
        ));
    }
    stream.read_exact(&mut buffer[..size])?;
    Ok(Some(size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_empty_maximum_and_multiple_distinct_datagrams() {
        let full = vec![0xac; MAX_DATAGRAM];
        let packets = [b"one\0two".as_slice(), b"", full.as_slice()];
        let mut wire = Vec::new();
        for payload in packets {
            send(&mut wire, payload).unwrap();
        }
        let mut source = wire.as_slice();
        let mut buffer = vec![0xff; MAX_DATAGRAM];
        for expected in packets {
            let size = receive(&mut source, &mut buffer).unwrap().unwrap();
            assert_eq!(&buffer[..size], expected);
        }
        assert_eq!(receive(&mut source, &mut buffer).unwrap(), None);
    }

    #[test]
    fn rejects_oversized_and_truncated_frames() {
        let mut buffer = vec![0u8; MAX_DATAGRAM];
        let mut invalid = u16::MAX.to_be_bytes();
        assert_eq!(
            receive(&mut invalid.as_slice(), &mut buffer)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        invalid[0] = 0;
        assert_eq!(
            receive(&mut invalid.as_slice(), &mut buffer)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            receive(&mut invalid[..1].as_ref(), &mut buffer)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            send(&mut Vec::new(), &vec![0u8; MAX_DATAGRAM + 1])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
