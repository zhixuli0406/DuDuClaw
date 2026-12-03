//! Ordered source bytes for engine version fingerprints (RM-230).
//! Concatenate without separators; order is part of the persisted contract.

macro_rules! fingerprint_groups {
    ($($name:ident => [$($path:literal),+ $(,)?]),+ $(,)?) => {
        #[allow(dead_code)]
        pub const GROUPS: &[(&str, &[&str])] = &[
            $((stringify!($name), &[$($path),+]),)+
        ];

        #[cfg(test)]
        #[test]
        fn causal_source_fingerprint_matches_embedded_sources() {
            use sha2::{Digest, Sha256};
            $(
                let mut hash = Sha256::new();
                $(hash.update(include_bytes!($path));)+
                assert_eq!(
                    format!("{:x}", hash.finalize()),
                    crate::source_fingerprints::$name,
                    stringify!($name),
                );
            )+
        }
    };
}

fingerprint_groups! {
    CAUSAL_SHA256 => [
        "causal_effect.rs",
        "causal_identify.rs",
        "causal_negative_control.rs",
    ],
}
