use argon2::{Algorithm, Argon2, Params, Version};

#[derive(Debug, Clone, Copy)]
pub struct KdfCost {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for KdfCost {
    fn default() -> Self {
        Self {
            m_kib: 128 * 1024,
            t: 3,
            p: 1,
        }
    }
}

pub fn derive(password: &str, salt: &[u8], cost: KdfCost) -> Result<[u8; 32], argon2::Error> {
    let params = Params::new(cost.m_kib, cost.t, cost.p, Some(32))?;
    let argon = Argon2::new(Algorithm::default(), Version::V0x13, params);
    let mut out = [0u8; 32];
    argon.hash_password_into(password.as_bytes(), salt, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_but_salted() {
        let cost = KdfCost {
            m_kib: 1024,
            t: 1,
            p: 1,
        };
        let a = derive("pw", b"saltsaltsaltsalt", cost).unwrap();
        let b = derive("pw", b"saltsaltsaltsalt", cost).unwrap();
        let c = derive("pw", b"otherotherothers", cost).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
