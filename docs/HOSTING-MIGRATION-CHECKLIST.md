# Static Hosting Guide — Cloudflare Pages (`getkineti.com`)

**Date:** November 23, 2026  
**Cost:** `$0/month` (Cloudflare Pages Free — commercial use permitted, works with private GitHub repos)  
**Vercel status:** Legacy `vercel.json` and `website/vercel.json` have been removed from the repository.

---

## 1. Why Cloudflare Pages Free (`$0/month`)

- **Commercial-safe at `$0`:** Cloudflare Pages Free permits commercial product websites with unlimited static requests and automatic TLS certificates.
- **Direct GitHub integration on private repos:** Connect `therawlogs/kineti` directly to Cloudflare Pages while keeping the repository **private** at `$0/month`—every merge to `main` auto-deploys `getkineti.com` in ~20 seconds.
- **Zero build step & native security headers:** The static site under `website/` is self-contained with zero frameworks, zero external CDN scripts, and zero trackers:
  - `website/index.html`
  - `website/docs.html`
  - `website/terms.html`
  - `website/privacy.html`
  - `website/security.html`
  - `website/404.html`
  - `website/styles.css`
  - `website/favicon.svg`, `website/favicon.ico`, `website/apple-touch-icon.png`
  - `website/sitemap.xml`
  - `website/robots.txt` (disallows Anthropic crawlers per `MITNC-1.0`)
  - `website/_headers` (enforces `nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, and zero-egress CSP)
- **Automatic clean URLs:** Cloudflare Pages automatically serves `/docs` → `/docs.html`, `/terms` → `/terms.html`, `/privacy` → `/privacy.html`, and `/security` → `/security.html`.

---

## 2. Connect GitHub (`therawlogs/kineti`) to Cloudflare Pages

1. Sign in to the **Cloudflare Dashboard** → **Workers & Pages** → **Create** → **Pages** → **Connect to Git**.
2. Authorize the **Cloudflare Pages GitHub App** and grant access **only** to `therawlogs/kineti` (works for both private and public repositories).
3. Select `therawlogs/kineti` and configure the build settings:
   - **Project name:** `getkineti`
   - **Production branch:** `main`
   - **Framework preset:** `None`
   - **Build command:** *(leave completely empty)*
   - **Build output directory:** `website`
4. Click **Save and Deploy**.
5. Verify the preview deployment (`https://getkineti.pages.dev`):
   - `/` loads the Crisp Light Editorial homepage, interactive 4-scene PR simulator, tabbed install switcher, and Source-Available (MITNC-1.0) + Founding Team Pilot pricing (`$1,500` / `$299/mo`).
   - `/docs.html`, `/terms.html`, `/privacy.html`, `/styles.css`, and `/favicon.svg` all return HTTP `200`.
   - Browser DevTools Network tab shows zero third-party requests, zero `404`s, and zero console errors.

*(Optional alternative: if you prefer not to grant GitHub App access at all, choose **Upload assets / Direct Upload** or `wrangler pages deploy website --project-name getkineti`.)*

---

## 3. Attach Custom Domain (`getkineti.com`) Without Breaking Email

1. Before editing DNS, screenshot/export all existing DNS records (`A`, `AAAA`, `CNAME`, `TXT`, `MX`, `SPF`, `DKIM`, `DMARC`).
   - **Critical:** Do **not** touch `MX` or email `TXT` (SPF/DKIM/DMARC) records so `hello@getkineti.com` and `security@getkineti.com` remain uninterrupted.
2. In your Cloudflare Pages project → **Custom domains**, add `getkineti.com` and `www.getkineti.com`.
3. Follow Cloudflare’s DNS prompt (flattened apex `CNAME` to `getkineti.pages.dev` if DNS is on Cloudflare, or the TXT verification + CNAME/ALIAS records provided by Cloudflare if DNS stays at your registrar).
4. Add a `301 Permanent Redirect` rule from `https://www.getkineti.com/*` → `https://getkineti.com/$1`.
5. Verify live HTTPS, routes, and security headers:
   ```bash
   curl -sSI https://getkineti.com/
   curl -sSI https://getkineti.com/docs.html
   curl -sSI https://getkineti.com/terms.html
   curl -sSI https://getkineti.com/privacy.html
   curl -sSI https://getkineti.com/security.html
   curl -sSI https://getkineti.com/styles.css
   curl -sSI https://getkineti.com/favicon.svg
   curl -sSI https://getkineti.com/robots.txt
   curl -sSI https://getkineti.com/sitemap.xml
   curl -sSI https://getkineti.com/kineti-cosmic-loop.mp4  # expect 404
   ```
6. Send a test email to `hello@getkineti.com` to confirm mail routing still works cleanly.

---

## 4. Alternative: GitHub Pages (`$0/month` Only on Public Repos)

If you ever prefer GitHub Pages instead of Cloudflare Pages:
- On a personal GitHub Free plan, GitHub Pages requires a **public** repository (either making `therawlogs/kineti` public later, or copying only `website/` into a separate public `therawlogs/getkineti-site` repo with `CNAME` and `.nojekyll`).
- All internal links in `website/` explicitly use `/docs.html`, `/terms.html`, and `/privacy.html`, so both Cloudflare Pages and GitHub Pages work cleanly with zero broken links.

---

## 5. Live TLS Certificate Chain Audit (Chrome & Edge March 15, 2027 P-256 CA Distrust)

In December 2026, NSA issued guidance flagging 256-bit elliptic curves (NIST P-256 and Ed25519/X25519) and urging transition to NIST post-quantum algorithms (ML-DSA / ML-KEM), and Chrome/Edge announced distrust of HTTPS certificate chains containing **ECDSA P-256 (`prime256v1`) root or intermediate CA keys** starting **March 15, 2027** (affecting chains such as Google Trust Services `WE1`).

Note that Kineti’s `kineti` CLI signs receipts and audit bundles completely offline using **FIPS 204 / RFC 9881 `ML-DSA-87`** (with read-only legacy Ed25519 verification), while `getkineti.com` HTTPS uses Cloudflare edge WebPKI certificates—so the website certificate chain must be audited separately.

### Audit command (run for both `getkineti.com` and `www.getkineti.com`)

```bash
TMPDIR_TLS="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_TLS"' EXIT

for host in getkineti.com www.getkineti.com; do
  echo "================ $host ================"
  openssl s_client -connect "${host}:443" -servername "$host" -showcerts </dev/null 2>/dev/null \
    | tee "$TMPDIR_TLS/${host}-handshake.txt" \
    | awk -v dir="$TMPDIR_TLS" -v h="$host" '
        /BEGIN CERTIFICATE/,/END CERTIFICATE/ {
          if (/BEGIN CERTIFICATE/) { a++ }
          out = dir "/" h "-cert" a ".pem"
          print > out
        }'
  grep -E "Protocol|Cipher|Server Temp Key|Peer signing digest" "$TMPDIR_TLS/${host}-handshake.txt" || true
  for f in "$TMPDIR_TLS/${host}"-cert*.pem; do
    echo "--- $(basename "$f") ---"
    openssl x509 -in "$f" -noout -subject -issuer -dates -text \
      | grep -E "Subject:|Issuer:|Public Key Algorithm:|ASN1 OID:|Not After"
  done
done
```

### Pass criteria

1. **Zero P-256 CA keys in the served chain:** Inspect every intermediate and root CA certificate (`cert2.pem`, `cert3.pem`, etc.). None may report `ASN1 OID: prime256v1` (`P-256` / `secp256r1`)—all CA keys must be **P-384 (`secp384r1`)**, **RSA-3072+**, or a future WebPKI post-quantum CA chain before March 15, 2027.
2. **Post-quantum hybrid TLS 1.3 key exchange:** `Server Temp Key` reports `X25519MLKEM768` (or a stronger NIST ML-KEM hybrid group) over TLS 1.3 on Cloudflare edge.

### Remediation if `WE1` (or another P-256 CA) is present

1. Open **Cloudflare Dashboard → `getkineti.com` → SSL/TLS → Edge Certificates**.
2. Inspect the active **Universal SSL** certificate issuer and intermediate chain. Cloudflare and Google Trust Services are rolling off P-256 intermediates (`WE1`) ahead of March 15, 2027.
3. If `WE1` (P-256) is still served as February 2027 approaches, trigger a Universal SSL CA rotation (or select a non-P-256 CA such as DigiCert / Let’s Encrypt P-384/RSA chain) and re-run the audit command above until every CA certificate in the served chain passes without `prime256v1`.
4. Confirm **SSL/TLS → Edge Certificates → Post-Quantum Encryption** remains enabled (Cloudflare serves `X25519MLKEM768` by default; note that OpenSSL 3.5+ or modern Chrome/Firefox is required on the client side to negotiate and display `X25519MLKEM768`).

### Release closeout site deployment (`deploy-website.yml`)

After publishing a release on GitHub/crates.io/npm (and updating `package.json`, `core-native/Cargo.toml`, `scripts/install.sh`, `website/`, and `README.md` in lockstep):

1. Run `python3 scripts/check-site-and-docs.py` locally (also enforced on every PR/push in `.github/workflows/kineti-gate.yml`).
2. Manually dispatch `.github/workflows/deploy-website.yml` (`environment: website-production`, requires `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` environment secrets + separate maintainer approval).
3. Confirm the workflow's post-deploy smoke check verifies `https://getkineti.com/` and `https://getkineti.com/docs.html` serve the exact `package.json` version (without leaking `1.4.0` upcoming-only claims on `website/index.html` while `1.3.0` is live).

### Baseline snapshot recorded December 6, 2026

Both `getkineti.com` and `www.getkineti.com` served:
- Leaf `CN=getkineti.com` (ECDSA 256-bit, valid `Nov 26 2026` – `Feb 24 2027 GMT`)
- Intermediate `CN=WE1` (`O=Google Trust Services`, **ECDSA P-256 / 256-bit**, valid through `Feb 20 2029 GMT`) — **needs re-audit on renewal before March 15, 2027**
- Root `CN=GTS Root R4` (ECDSA P-384 / 384-bit)


