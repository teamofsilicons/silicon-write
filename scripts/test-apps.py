#!/usr/bin/env python3
"""Writes the apps file for the local Silicon Accounts stack: `write`, and `ting` for the stand-in.

    python3 scripts/test-apps.py ~/.silicon-write-test/apps.json

`accounts-seed --fake-apps FILE` then makes these apps in that stack, and scripts/dev-env.sh and the
end-to-end tests read the secrets from the same file. The secrets are random and only work there.
A file that exists is kept, because the stack already knows its secrets. Never commit it.
"""
import json
import os
from pathlib import Path
import secrets
import sys


def app(app_id, name, description, homepage, redirects, webhook=None):
    made = {
        "app_id": app_id,
        "name": name,
        "description": description,
        "homepage_url": homepage,
        "owner_id": "c:write_dev",
        "owner_email": "write.dev@example.test",
        "secret": f"sa_app_{app_id}_{secrets.token_urlsafe(30)}",
        "status": "active",
        "created_at": "2026-10-01T09:00:00.000Z",
        "signin_defaults": {
            "methods": {"email": True, "phone": False, "google": True, "apple": True},
            "method_order": ["google", "apple", "email"],
            "required_fields": [],
            "optional_fields": ["email"],
            "allow_signup": True,
            "remember_browser": True,
            "device_flow": True,
            "public_client": True,
            "redirect_uris": redirects,
            "allowed_origins": sorted({"/".join(url.split("/")[:3]) for url in redirects}),
            "allowed_email_domains": [],
        },
    }
    if webhook:
        made["webhook_url"] = webhook
        made["webhook_secret"] = f"whsec_{secrets.token_urlsafe(30)}"
    return made


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python3 scripts/test-apps.py FILE")
    path = Path(sys.argv[1])
    path.parent.mkdir(parents=True, exist_ok=True)
    apps = [
        # The website on :4370, and the one the browser tests start on :4380.
        app("write", "Silicon Write", "Docs for Carbons and Silicons.", "http://localhost:4370/",
            ["http://localhost:4370/auth/callback", "http://127.0.0.1:4370/auth/callback", "http://127.0.0.1:4380/auth/callback"],
            webhook="http://127.0.0.1:4371/v1/webhooks/accounts"),
        app("ting", "Silicon Ting", "The local stand-in (e2e/ting-stub.mjs).", "http://127.0.0.1:4372/",
            ["http://127.0.0.1:4372/auth/callback"]),
    ]
    try:
        file = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        print(f"{path} exists and is kept.")
        return
    with os.fdopen(file, "w") as stream:
        json.dump({"version": 1, "apps": apps}, stream, indent=2)
        stream.write("\n")
    print(f"Wrote {path} with the apps {', '.join(a['app_id'] for a in apps)}.")


if __name__ == "__main__":
    main()
