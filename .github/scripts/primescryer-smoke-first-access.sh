#!/usr/bin/env bash
# Completes first access on a freshly started Scryer container for the image
# smoke test and leaves a bearer header for the caller's GraphQL probes.
#
# Usage: primescryer-smoke-first-access.sh <container> <graphql-url> <work-dir>
#
# The setup code, the password and the session token never reach an output,
# the environment or the log: they are masked and kept in <work-dir>, which is
# created with mode 0700. On success <work-dir>/auth.hdr (mode 0600) holds the
# authorization header line. <work-dir>/setup.env always receives the outcome
# as SETUP_HTTP, SETUP_COMPLETED and SETUP_ERRORS lines, without secrets.
set -euo pipefail

container=${1:?container name}
url=${2:?graphql url}
work=${3:?work dir}

mkdir -p "$work"
chmod 700 "$work"

setup_code=""
for attempt in $(seq 1 30); do
  setup_code=$(docker logs "$container" 2>&1 \
    | sed -nE 's/.*Scryer one-time setup code: ([A-Z0-9]{3}-[A-Z0-9]{3}).*/\1/p' | tail -n 1)
  [ -n "$setup_code" ] && break
  sleep 1
done
if [ -z "$setup_code" ]; then
  echo "::error::$container: setup code not found in the container output"
  exit 1
fi
echo "::add-mask::$setup_code"

password=$(openssl rand -base64 48 | tr -d '\n/+=')
echo "::add-mask::$password"

jq -n --arg code "$setup_code" --arg pw "$password" '{
  query: "mutation PrimeScryerSmokeSetup($input: CompleteInitialAuthenticationInput!) { completeInitialAuthentication(input: $input) { completed login { token } } }",
  variables: { input: { mode: "PASSWORD", password: $pw, acknowledgeNoAuthentication: false, setupCode: $code } }
}' > "$work/setup.json"
setup_http=$(curl -s -o "$work/setup.out" -w '%{http_code}' --max-time 60 \
  -H 'content-type: application/json' --data @"$work/setup.json" "$url" || true)
token=$(jq -r '.data.completeInitialAuthentication.login.token // empty' "$work/setup.out" 2>/dev/null || true)
completed=$(jq -r '.data.completeInitialAuthentication.completed // false' "$work/setup.out" 2>/dev/null || echo false)
setup_codes=$(jq -r '[.errors[]? | "\(.extensions.code // "-")/\(.extensions.reason // "-")"] | join(", ")' "$work/setup.out" 2>/dev/null || echo "unparsed")
[ -n "$token" ] && echo "::add-mask::$token"
rm -f "$work/setup.json" "$work/setup.out"
{
  echo "SETUP_HTTP=$setup_http"
  echo "SETUP_COMPLETED=$completed"
  echo "SETUP_ERRORS=${setup_codes:--}"
} > "$work/setup.env"
if [ "$completed" != true ] || [ -z "$token" ]; then
  echo "::error::$container: first access did not complete (HTTP $setup_http, codes: ${setup_codes:--})"
  exit 1
fi

(
  umask 077
  printf 'authorization: Bearer %s\n' "$token" > "$work/auth.hdr"
)
