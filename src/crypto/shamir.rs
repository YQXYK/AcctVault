use zeroize::Zeroize;

/// GF(2^8) with the AES polynomial x^8 + x^4 + x^3 + x + 1 (0x11b).
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut acc = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            acc ^= a;
        }
        let high = a & 0x80;
        a <<= 1;
        if high != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    acc
}

fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    let mut result = 1u8;
    let mut base = a;
    let mut exp = 254u8;
    while exp > 0 {
        if exp & 1 == 1 {
            result = gf_mul(result, base);
        }
        base = gf_mul(base, base);
        exp >>= 1;
    }
    result
}

/// A 2-of-3 split of a secret. Each share is `(index, bytes)` where index is 1..=3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub index: u8,
    pub bytes: Vec<u8>,
}

impl Drop for Share {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

/// Splits `secret` into three shares; any two reconstruct it.
pub fn split(secret: &[u8]) -> [Share; 3] {
    let coefficient: Vec<u8> = (0..secret.len())
        .map(|_| super::random_bytes::<1>()[0])
        .collect();

    let mut shares = [
        Share {
            index: 1,
            bytes: vec![0u8; secret.len()],
        },
        Share {
            index: 2,
            bytes: vec![0u8; secret.len()],
        },
        Share {
            index: 3,
            bytes: vec![0u8; secret.len()],
        },
    ];

    for (i, byte) in secret.iter().enumerate() {
        let a = coefficient[i];
        for share in shares.iter_mut() {
            share.bytes[i] = byte ^ gf_mul(a, share.index);
        }
    }
    shares
}

pub fn combine(a: &Share, b: &Share) -> Option<Vec<u8>> {
    if a.index == 0 || b.index == 0 || a.index == b.index || a.bytes.len() != b.bytes.len() {
        return None;
    }
    let x1 = a.index;
    let x2 = b.index;
    let denom = x1 ^ x2;
    if denom == 0 {
        return None;
    }
    let inv = gf_inv(denom);
    let l1 = gf_mul(x2, inv);
    let l2 = gf_mul(x1, inv);
    let mut out = Vec::with_capacity(a.bytes.len());
    for (u, v) in a.bytes.iter().zip(b.bytes.iter()) {
        out.push(gf_mul(*u, l1) ^ gf_mul(*v, l2));
    }
    Some(out)
}

/// Reconstructs the share at `target_index` from any two shares.
pub fn third_share(a: &Share, b: &Share, target_index: u8) -> Option<Share> {
    if a.index == 0
        || b.index == 0
        || target_index == 0
        || a.index == b.index
        || a.bytes.len() != b.bytes.len()
    {
        return None;
    }
    let denom = a.index ^ b.index;
    let inv = gf_inv(denom);
    let l1 = gf_mul(target_index ^ b.index, inv);
    let l2 = gf_mul(target_index ^ a.index, inv);
    let mut bytes = vec![0u8; a.bytes.len()];
    for i in 0..a.bytes.len() {
        bytes[i] = gf_mul(a.bytes[i], l1) ^ gf_mul(b.bytes[i], l2);
    }
    Some(Share {
        index: target_index,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pair_recovers() {
        let secret = b"0123456789abcdef0123456789abcdef";
        let shares = split(secret);
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            let recovered = combine(&shares[i], &shares[j]).unwrap();
            assert_eq!(recovered, secret);
        }
    }

    #[test]
    fn single_share_is_not_enough() {
        let secret = b"top secret material";
        let shares = split(secret);
        assert_ne!(shares[0].bytes, secret);
        assert_ne!(shares[1].bytes, secret);
        assert_ne!(shares[2].bytes, secret);
    }

    #[test]
    fn rejects_bad_input() {
        let shares = split(b"abc");
        assert!(combine(&shares[0], &shares[0]).is_none());
    }

    #[test]
    fn recovers_third_share_from_pair_and_secret() {
        let secret = b"another secret value!";
        let shares = split(secret);
        let rebuilt = third_share(&shares[1], &shares[2], shares[0].index).unwrap();
        assert_eq!(rebuilt.bytes, shares[0].bytes);
        let alt = combine(&rebuilt, &shares[1]).unwrap();
        assert_eq!(alt, secret);
    }
}
