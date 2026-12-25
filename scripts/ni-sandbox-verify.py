"""
Network International's wire format, checked against a real sandbox.

    python scripts/ni-sandbox-verify.py

It signs in and creates an order the way
services/payments/src/infrastructure/external/network_international.rs does:

  1. POST /identity/auth/access-token with `Authorization: Basic <API key as
     given>` and an empty body, which returns a short-lived access token.
  2. POST /transactions/outlets/<outlet>/orders with that token as Bearer and
     the vnd.ni-payment.v2+json media type.

It then prints NI's order `reference` next to the merchantOrderReference sent,
and reports any field the adapter reads that is missing.

Webhooks are not body-signed, so there is nothing to recompute here: NI sends
the header entered in its portal (Header Key `X-Webhook-Secret` in NI's guide,
Header Value your secret). Give the service the same pair as
NETWORK_INTERNATIONAL__WEBHOOK_HEADER_KEY / ..._HEADER_VALUE. With an
"Encryption Key" set in the portal the body is also AES-256-CBC encrypted:
NETWORK_INTERNATIONAL__WEBHOOK_ENCRYPTION_KEY.

Creates one sandbox order. Charges nothing, captures nothing. Sandbox only --
it refuses to run against a base URL that does not look like a sandbox unless
you set NI_VERIFY_ALLOW_PROD=1.

Configuration (the same names the service uses, so a working .env just works):
    NETWORK_INTERNATIONAL__BASE_URL    e.g. https://api-gateway.sandbox.ngenius-payments.com
    NETWORK_INTERNATIONAL__API_KEY
    NETWORK_INTERNATIONAL__OUTLET_REF
"""

import json
import os
import sys
import uuid
import urllib.error
import urllib.request

BASE_URL = os.environ.get("NETWORK_INTERNATIONAL__BASE_URL", "").rstrip("/")
API_KEY = os.environ.get("NETWORK_INTERNATIONAL__API_KEY", "")
OUTLET_REF = os.environ.get("NETWORK_INTERNATIONAL__OUTLET_REF", "")


def die(msg):
    print("\n  " + msg + "\n", file=sys.stderr)
    sys.exit(1)


def send(url, data, headers):
    req = urllib.request.Request(url, data=data, method="POST", headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return resp.status, json.loads(resp.read().decode())
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace")


def sign_in():
    status, resp = send(
        BASE_URL + "/identity/auth/access-token",
        b"",
        {
            "Authorization": "Basic " + API_KEY,
            "Content-Type": "application/vnd.ni-identity.v1+json",
        },
    )
    if status != 200 or not isinstance(resp, dict) or "access_token" not in resp:
        die("Sign-in failed with status " + str(status) + ".")
    return resp["access_token"]


def post_payment(url, payload, token):
    media = "application/vnd.ni-payment.v2+json"
    return send(
        url,
        json.dumps(payload).encode(),
        {"Authorization": "Bearer " + token, "Content-Type": media, "Accept": media},
    )


def main():
    missing = [
        name
        for name, value in [
            ("NETWORK_INTERNATIONAL__BASE_URL", BASE_URL),
            ("NETWORK_INTERNATIONAL__API_KEY", API_KEY),
            ("NETWORK_INTERNATIONAL__OUTLET_REF", OUTLET_REF),
        ]
        if not value
    ]
    if missing:
        die("Set these first: " + ", ".join(missing))

    if "sandbox" not in BASE_URL and os.environ.get("NI_VERIFY_ALLOW_PROD") != "1":
        die(
            BASE_URL + " does not look like a sandbox, and this creates a real "
            "order.\n  Set NI_VERIFY_ALLOW_PROD=1 if you genuinely mean it."
        )

    # The adapter sends payment_intents.id here; any UUID stands in for it.
    merchant_ref = str(uuid.uuid4())
    url = BASE_URL + "/transactions/outlets/" + OUTLET_REF + "/orders"
    payload = {
        "action": "SALE",
        "amount": {"currencyCode": "AED", "value": 2200},
        "merchantOrderReference": merchant_ref,
        "merchantAttributes": {"redirectUrl": "https://example.invalid/payment/return"},
    }

    print("POST " + url)
    print("  merchantOrderReference we sent: " + merchant_ref + "\n")

    status, resp = post_payment(url, payload, sign_in())
    if status >= 400 or not isinstance(resp, dict):
        die("NI returned " + str(status) + ":\n\n" + str(resp))

    print("NI returned " + str(status) + ". Full response:\n")
    print(json.dumps(resp, indent=2))
    print()

    ni_reference = resp.get("reference")
    checkout = (resp.get("_links") or {}).get("payment", {}).get("href")

    # These two field names are what the adapter deserializes. If either is
    # absent, create_session fails at runtime however good the credentials are.
    if ni_reference is None:
        print("  MISMATCH: no `reference` field. `CreateOrderResponse.reference`")
        print("            in network_international.rs will fail to deserialize.")
    if checkout is None:
        print("  MISMATCH: no `_links.payment.href`. The adapter has nowhere to")
        print("            send the customer.")

    print("What to compare when the webhook arrives:")
    print("  our merchantOrderReference : " + merchant_ref)
    print("  NI's own `reference`         : " + str(ni_reference))
    print()
    if checkout:
        print("\n  Pay the sandbox order here to fire a real webhook:\n    " + checkout)


def verify_partial_capture(order_ref, payment_ref, authorized_value):
    """Ask NI the one question ADR-0017's foodcourt case turns on.

    A foodcourt basket authorizes the whole table, then some stalls accept and
    some refuse, so only the accepted subtotal may be taken. Our adapter can
    already express that -- `PaymentGateway::capture` has always carried an
    amount and posts it to NI's captures endpoint -- but whether NI ACCEPTS a
    value below the authorization, and what becomes of the untaken remainder,
    has never been observed.

    Two outcomes, and they mean different things:

      * accepted -> the acceptance barrier is buildable as designed, and the
        only open question is whether the remainder auto-releases or needs an
        explicit void (which the response body below should hint at).
      * rejected -> partial capture is NOT available on this account, and the
        foodcourt needs the fallback ADR-0017 names: per-leg authorization at
        checkout, N holds captured or voided independently.

    Requires an order that has actually been PAID through the hosted page --
    an authorization hold cannot be captured before it exists.
    """
    partial = max(1, authorized_value // 2)
    url = (
        BASE_URL
        + "/transactions/outlets/"
        + OUTLET_REF
        + "/orders/"
        + order_ref
        + "/payments/"
        + payment_ref
        + "/captures"
    )
    print("\n== partial capture probe ==")
    print("  authorized: " + str(authorized_value))
    print("  capturing:  " + str(partial) + "  (deliberately less)")

    status, body = post_payment(
        url, {"amount": {"currencyCode": "AED", "value": partial}}, sign_in()
    )
    print("  HTTP " + str(status))
    print("  " + (json.dumps(body)[:900] if isinstance(body, dict) else str(body)[:900]))

    if 200 <= status < 300:
        print("\n  -> NI ACCEPTED a capture below the authorization.")
        print("     The acceptance barrier is buildable as designed.")
        print("     Now read the body above for the remainder: does it show the")
        print("     order settled at the partial amount, or still holding the")
        print("     difference? That decides whether an explicit void is needed.")
    else:
        print("\n  -> NI REFUSED the partial capture.")
        print("     Partial capture is not available on this account, so the")
        print("     foodcourt needs the per-leg-authorization fallback instead:")
        print("     N holds opened at checkout, each captured or voided alone.")
        print("     Do NOT ship the acceptance barrier against this account.")


if __name__ == "__main__":
    main()

    # Opt-in, because it needs a real PAID order and it moves sandbox money.
    #
    #   NI_VERIFY_CAPTURE=<orderRef>:<paymentRef>:<authorizedValue>     #       python scripts/ni-sandbox-verify.py
    #
    # Get the two references by completing the hosted payment page that step 1
    # printed, then reading them from the order in NI's portal.
    probe = os.environ.get("NI_VERIFY_CAPTURE", "")
    if probe:
        parts = probe.split(":")
        if len(parts) != 3 or not parts[2].isdigit():
            die("NI_VERIFY_CAPTURE must be <orderRef>:<paymentRef>:<authorizedValue>")
        verify_partial_capture(parts[0], parts[1], int(parts[2]))
