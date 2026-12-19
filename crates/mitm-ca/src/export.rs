//! Certificate export. Both functions read only `LoadedCa::cert_der`, so key bytes
//! cannot reach their output.

use crate::key::LoadedCa;

/// The PEM label of an X.509 certificate.
const CERTIFICATE_LABEL: &str = "CERTIFICATE";

/// Renders the CA certificate as PEM, from its DER encoding.
pub fn export_pem(ca: &LoadedCa) -> String {
    pem::encode(&pem::Pem::new(CERTIFICATE_LABEL, ca.cert_der.as_slice()))
}

/// The DER encoding of the CA certificate.
pub fn export_der(ca: &LoadedCa) -> &[u8] {
    &ca.cert_der
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fingerprint::CaFingerprint;
    use crate::key::CaKey;

    fn sample_ca() -> LoadedCa {
        let key_pair = rcgen::KeyPair::generate().expect("generate test key");
        let params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
        let cert = params.self_signed(&key_pair).expect("self sign");
        let cert_der = cert.der().to_vec();
        let fingerprint = CaFingerprint::from_der(&cert_der);
        LoadedCa {
            cert_der,
            key: CaKey::new(key_pair),
            fingerprint,
        }
    }

    #[test]
    fn pem_round_trips_to_the_certificate_der() {
        let ca = sample_ca();
        let text = export_pem(&ca);
        assert!(text.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(!text.contains("PRIVATE KEY"));
        let decoded = pem::parse(&text).expect("parse pem");
        assert_eq!(decoded.tag(), "CERTIFICATE");
        assert_eq!(decoded.contents(), ca.cert_der.as_slice());
    }

    #[test]
    fn der_is_the_certificate_bytes() {
        let ca = sample_ca();
        assert_eq!(export_der(&ca), ca.cert_der.as_slice());
    }
}
