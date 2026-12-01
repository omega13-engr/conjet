//! Private, versioned notification carried only on an owned native FUSE lease.
//! The bundled Linux patch interprets these as inode events, never file writes.
pub const CODE: u32 = 0x434a;
pub const INIT_MARKER: u32 = 0x434a0001;
pub const SIZE: usize = 32;
pub const DELETE: u32 = 1;
pub const MODIFY: u32 = 2;
pub const MOVE: u32 = 3;

pub fn frame(inode: u64, kind: u32) -> [u8; SIZE] {
    let mut out = [0; SIZE];
    out[..4].copy_from_slice(&(SIZE as u32).to_le_bytes());
    out[4..8].copy_from_slice(&CODE.to_le_bytes());
    out[16..24].copy_from_slice(&inode.to_le_bytes());
    out[24..28].copy_from_slice(&kind.to_le_bytes());
    out
}

pub fn notification(bytes: &[u8]) -> bool {
    if bytes.len() != SIZE
        || bytes[..4] != (SIZE as u32).to_le_bytes()
        || bytes[4..8] != CODE.to_le_bytes()
        || bytes[8..16] != [0; 8]
        || bytes[28..32] != [0; 4]
    {
        return false;
    }
    let inode = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let kind = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
    inode > 1 && matches!(kind, DELETE | MODIFY | MOVE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_are_inode_scoped_and_probe_is_not_an_event() {
        for kind in [DELETE, MODIFY, MOVE] {
            assert!(notification(&frame(42, kind)));
        }
        for (inode, kind) in [(0, 0), (1, MODIFY), (42, 0), (42, 4)] {
            assert!(!notification(&frame(inode, kind)));
        }
        let mut event = frame(42, DELETE);
        event[8] = 1;
        assert!(!notification(&event));
        event[8] = 0;
        event[28] = 1;
        assert!(!notification(&event));
        assert!(!notification(&event[..31]));
    }
}
