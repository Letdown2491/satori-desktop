# Security Policy

## Reporting a vulnerability

Please use GitHub's **private security advisory** for this repository
(Security → Advisories → Report a vulnerability) instead of a public issue.
Include the version or commit you run, your platform, and a minimal
reproduction. You should get an acknowledgement within a few days.

## Scope

- Anything that defeats the NIP-46 boundary: master-key handling, transport
  secret leakage, bunker pairing bypasses, session-file theft or upgrade.
- The network guard: bypasses of relay screening, the consent ledger, the
  media/URI guards, or the SOCKS transport's fail-closed resolution.
- Secret Service / keyring storage of session material.
- Wallets and zaps: anything that loses, steals or hides money in the Scruple wallet or a zap, or leaks its 24 words, eCash tokens or the Lightning connection secret.
- Anything that lets remote content (event fields, media URIs, NIP-46
  payloads) reach private addresses or exfiltrate data.

## Out of scope

- Vulnerabilities in Nostr relays themselves, or in the bunker/signer app
  the user pairs with (report those upstream).
- Reports that only show standard desktop-app exposure on a hostile local
  machine (rooted OS, malicious user account). The threat model starts at
  the network boundary and at remote content.
