"""Enrols a password and a TOTP authenticator for a Kanidm person through
the credential-update API, starting from a reset token.

Kanidm's default account policy requires multi-factor authentication for
persons, so the test account gets password + TOTP; nothing is relaxed.

    python3 -I provision.py BASE_URL CA_FILE RESET_TOKEN PASSWORD
    -> prints the TOTP secret (base64) on stdout
"""
import base64
import hashlib
import hmac
import json
import ssl
import struct
import sys
import time
import urllib.error
import urllib.request


def main() -> None:
    base, ca, token, password = sys.argv[1:5]
    ctx = ssl.create_default_context(cafile=ca)

    def post(path, body):
        req = urllib.request.Request(
            base + path,
            data=json.dumps(body).encode(),
            method="POST",
            headers={"Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, context=ctx, timeout=10) as r:
                return json.loads(r.read() or b"null")
        except urllib.error.HTTPError as e:
            raise SystemExit(f"{path}: HTTP {e.code}: {e.read()[:300]!r}") from None

    def totp(key: bytes) -> int:
        counter = int(time.time()) // 30
        mac = hmac.new(key, struct.pack(">Q", counter), hashlib.sha256).digest()
        offset = mac[-1] & 0x0F
        return (struct.unpack(">I", mac[offset:offset + 4])[0] & 0x7FFFFFFF) % 1_000_000

    session, _ = post("/v1/credential/_exchange_intent", token)
    post("/v1/credential/_update", [{"password": password}, session])
    status = post("/v1/credential/_update", ["totpgenerate", session])
    reg = status["mfaregstate"]["TotpCheck"]
    if reg["algo"] != "sha256" or reg["digits"] != 6 or reg["step"] != 30:
        raise SystemExit(f"unexpected TOTP parameters: {reg}")
    key = bytes(reg["secret"])
    status = post("/v1/credential/_update", [{"totpverify": [totp(key), "checkgate-ci"]}, session])
    if not status.get("can_commit"):
        raise SystemExit(f"credentials not committable: {status.get('warnings')}")
    post("/v1/credential/_commit", session)
    print(base64.b64encode(key).decode())


if __name__ == "__main__":
    main()
