# Certificate authority

| Part | State | Delivered by |
|---|---|---|
| Creating, loading, exporting, and fingerprinting the root CA | Built | [foundation](../.kiro/specs/mitm-logger-foundation/design.md) (`mitm-ca`) |
| Leaf_Certificate issuance and its cache | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md), section "mitm-ca additions" |
| Serving the root certificate from a URL | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md), section "Certificate retrieval responses" |
| A Docker image for running the proxy on macOS | Planned | No spec covers it yet |

The CA_Provider is the `mitm-ca` Adapter. Everything under "Built" was run against the debug binary. The conventions that code follows are in [ca-and-configuration.md](../.kiro/steering/project/ca-and-configuration.md).

## Why a local CA

To read the traffic of a TLS connection, the Interceptor terminates TLS from the client. The client accepts that only if the certificate it receives chains to a root it trusts. MITM_Logger therefore has its own root CA, which the operator creates once and imports into the trust store of the machines whose traffic is recorded. The proxy then signs one Leaf_Certificate per upstream server certificate (see [interception.md](interception.md)).

Two rules follow from the risk. The CA is created only by an explicit command, so the operator knows which certificate they trust, and it is never replaced. And the private key never leaves its file: nothing exports, logs, or prints it.

## Commands

The commands are built. Each takes the global flags (`--ca-path`, `--config`, and the log flags), and each exits with the statuses in [configuration.md](configuration.md).

```sh
mitm-logger ca init                  # create the CA, print its fingerprint
mitm-logger ca fingerprint           # print the fingerprint again
mitm-logger ca export ca-cert.pem    # write the certificate (PEM) to a file
mitm-logger ca export --format der ca-cert.der
mitm-logger ca export                # PEM to standard output
```

- `ca init` creates the CA at the CA path. It fails with status 1 and changes nothing when a CA file already exists: `CA file <path>/ca-key.pem already exists; refusing to replace it`. This is the only command that creates a CA. `run`, `ca export`, and `ca fingerprint` never create, repair, or modify one.
- `ca export` writes the certificate only, as `pem` (the default) or `der`, to the named file or to standard output. An existing output file is overwritten. The export functions take certificate bytes only, so the key cannot reach them.
- `ca fingerprint` and `ca init` print the CA_Fingerprint on standard output.

## The CA

The certificate is self-signed, with:

| Field | Value |
|---|---|
| Subject and issuer | `CN=MITM Logger Local CA` |
| Public key | ECDSA, P-256 |
| Signature | `ecdsa-with-SHA256` |
| Validity | 10 years from creation |
| Basic constraints | `CA:TRUE`, critical |
| Key usage | Certificate Sign, CRL Sign, critical |
| Serial number | 16 random bytes |

The CA_Fingerprint is the SHA-256 hash of the DER encoding of the certificate, written as 64 lowercase hexadecimal characters. `openssl x509 -in ca-cert.pem -noout -fingerprint -sha256` prints the same hash in uppercase with colons, and `sha256sum` of the DER export gives the same 64 characters. All printing goes through one `Display` implementation.

## Files and permissions

The CA path is a directory. The default is `<user config dir>/mitm-logger/ca`, where the user config dir is `$XDG_CONFIG_HOME`, or `$HOME/.config` when that is unset or empty.

```text
<ca path>/            mode 0700
  ca-key.pem          mode 0600   private key, PKCS#8 PEM
  ca-cert.pem         mode 0644   self-signed certificate
```

```text
$ mitm-logger --ca-path ./ex ca init
$ stat -c '%a %n' ex ex/*
700 ex
644 ex/ca-cert.pem
600 ex/ca-key.pem
```

### How `ca init` writes

Both files are written to temporary names in the same directory (`.ca-key.pem.tmp.<pid>` and `.ca-cert.pem.tmp.<pid>`), flushed, and then linked to their final names without replacing an existing file, the key first and the certificate last. A failure removes only what that call created. Because the link fails when the name exists, two processes that run `ca init` at the same time cannot overwrite each other's CA. A stale temporary file from another process is never removed.

### How a CA is loaded

`run` loads the CA before it does anything else, and refuses to start without it. The loader never modifies a file. It reports each of these, with the CA path in the message, and names `mitm-logger ca init` when no CA exists:

- neither file exists
- exactly one file exists
- a file is unreadable or unparsable
- the key does not match the certificate
- the certificate is not valid now
- the key file grants any permission to group or other users (`has permissions 0640; group and other users must have none`), and the mode is left unchanged

A missing CA, for example, prints:

```text
mitm-logger: no CA found at <path>: neither the key file nor the certificate file exists; run `mitm-logger ca init` to create one
```

and exits with status 1.

## Trusting the root certificate

These steps are generic suggestions and have not been tested by this project. Adjust them to your system. Trust the certificate only on machines you control, and compare the fingerprint first. Anyone who holds `ca-key.pem` can impersonate any site to a machine that trusts this certificate, so protect the key file and the machine it lives on.

macOS, system keychain:

```sh
sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain ca-cert.pem
```

Debian and Ubuntu:

```sh
sudo cp ca-cert.pem /usr/local/share/ca-certificates/mitm-logger-ca.crt
sudo update-ca-certificates
```

Fedora and RHEL:

```sh
sudo cp ca-cert.pem /etc/pki/ca-trust/source/anchors/mitm-logger-ca.pem
sudo update-ca-trust
```

Some applications, such as Firefox and Java, keep their own trust store and need the certificate imported there.

The macOS trust steps are untested: CI builds on macOS but does not run them. Running the proxy in Docker on macOS is a likely route, and no Docker image or Dockerfile is provided yet. One is planned, and no spec covers it yet.

## Leaf_Certificates (designed, not built)

The relay design adds `LeafIssuer` to `mitm-ca`. It is not in the code, and the design may change.

- **One certificate per upstream certificate.** The issuer hashes the verified upstream end-entity certificate with SHA-256 and uses the hash as the cache key. It reads the DNS names and IP addresses from the subject alternative name extension, copies them unchanged and in order (wildcards included), and ignores other name types. An upstream certificate with no DNS or IP name is an error. Because the Leaf_Certificate carries the same names, a client accepts it for exactly the names it would accept for the upstream certificate.
- **The certificate.** A fresh ECDSA P-256 key per Leaf_Certificate. Subject `O=MITM Logger, CN=MITM Logger Leaf`, not a CA, key usage `digitalSignature`, extended key usage `serverAuth`, and a random 16-byte serial. It is valid from one hour before issuance (for clock skew) for 90 days, and the cache replaces it one day before it expires. The CA signs it.
- **Cache.** The cache holds at most `relay.leaf_cache_entries` certificates (1,024 by default), evicts the least recently used, and issues once per upstream certificate even when many connections ask for it at the same time.
- **The key stays private.** A leaf key's `Debug` output is redacted, and it is passed only to the TLS library.

## Certificate retrieval (designed, not built)

So that an operator can fetch the root certificate with a browser or `curl` through the proxy, a Proxy_Listener answers requests addressed to itself:

| Method | Path | Response |
|---|---|---|
| GET | `/ca.pem` (the configured `relay.cert_path`) | `200`, `application/x-pem-file`, exactly one PEM certificate |
| GET | `/` | `200`, plain text with the certificate path and the CA_Fingerprint |
| any other method | any | `405` with `Allow: GET` |
| GET | any other path | `404` |

The response never contains key material. The startup log entry `ca loaded` gains a `cert_url` field, formed from the first Proxy_Listener address and the path. Compare the fingerprint of a downloaded certificate with the one `ca fingerprint` prints before you trust it.
