#!/usr/bin/env bash
# Apply D1 migrations (production and preview) and deploy the Worker without
# wiping Cloudflare Dashboard runtime variables (`--keep-vars`). Any plaintext
# variable present in the build environment is forwarded via `--var`; unset
# variables are omitted so they never overwrite existing runtime vars with an
# empty string.
set -euo pipefail

cd "$(dirname "$0")/.."

wrangler d1 migrations apply replybots --remote

if grep -q '^\[\[previews\.d1_databases\]\]' wrangler.toml; then
    trap 'rm -f wrangler.preview-migrate.toml' EXIT
    node -e '
      const fs = require("fs");
      const toml = fs.readFileSync("wrangler.toml", "utf8");
      const m = toml.match(/\[\[previews\.d1_databases\]\][\s\S]*?(?=\n\[|$)/);
      if (!m) process.exit(1);
      fs.writeFileSync(
        "wrangler.preview-migrate.toml",
        "name = \"replybots\"\ncompatibility_date = \"2024-01-01\"\n\n" +
          m[0].replace("[[previews.d1_databases]]", "[[d1_databases]]") +
          "\n"
      );
    '
    wrangler d1 migrations apply replybots-preview --remote --config wrangler.preview-migrate.toml
    rm -f wrangler.preview-migrate.toml
fi

args=()
for key in \
    PUBLIC_BASE_URL \
    META_APP_ID \
    META_LOGIN_CONFIG_ID \
    WHATSAPP_SIGNUP_CONFIG_ID \
    RAZORPAY_KEY_ID \
    EMAIL_DOMAIN \
    WHATSAPP_WABA_ID \
    NOTIFY_WHATSAPP_PHONE_NUMBER_ID \
    NOTIFY_WHATSAPP_WABA_ID \
    NOTIFY_WHATSAPP_TEMPLATE_NAME \
    NOTIFY_WHATSAPP_TEMPLATE_LANG
do
    val="${!key:-}"
    if [ -n "$val" ]; then
        args+=(--var "${key}:${val}")
    fi
done

exec wrangler deploy --keep-vars "${args[@]}"
