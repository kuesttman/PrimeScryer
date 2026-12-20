#!/usr/bin/env bash
# Registry operations for the image publish path, through the OCI distribution
# API on ghcr.io. Decisions come from HTTP status codes and manifest content,
# never from error text. Every curl call starts with -q, so no curl
# configuration file of the environment can add redirects or tracing.
#
# Credentials come from GHCR_USER and GHCR_PASSWORD (the workflow token). The
# registry token is masked and never printed or put on a command line.
#
# Only a single-platform image manifest (OCI or Docker v2) counts as an
# image. An index or manifest list is never accepted: the build is amd64 only
# and the smoke test exercises exactly one image.
#
# Usage:
#   primescryer-ghcr.sh state <repo> <tag> [image-id]
#       Prints "absent" when the manifest GET answers 404, "same" when it
#       answers 200 with a single image manifest that is the image with that
#       local image ID (manifest digest or config digest), and "present" when
#       it answers 200 otherwise, an index included. Any other answer, or a
#       manifest that cannot be inspected, fails.
#   primescryer-ghcr.sh promote <repo> <from-tag> <to-tag> <image-id>
#       Reads <from-tag> once, requires it to be that single image manifest,
#       requires <to-tag> to answer 404 right before the write, puts the same
#       verified bytes under <to-tag> and checks that <to-tag> then resolves
#       to the approved digest, which it prints.
set -euo pipefail
shopt -s inherit_errexit

: "${GHCR_USER:?}" "${GHCR_PASSWORD:?}"
registry=https://ghcr.io
accept="application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json"

work=$(mktemp -d)
cleanup() {
  rm -f "$work"/*
  rmdir "$work"
}
trap cleanup EXIT

fail() {
  echo "::error::$*" >&2
  exit 1
}

token=""
get_token() {
  local repo=$1 scope=$2 http
  if ! http=$(printf 'user = "%s:%s"\n' "$GHCR_USER" "$GHCR_PASSWORD" \
    | curl -q -sS --max-time 30 -K - -o "$work/token.json" -w '%{http_code}' \
      "$registry/token?service=ghcr.io&scope=repository:${repo}:${scope}"); then
    fail "registry token request for $repo ($scope) did not complete"
  fi
  [ "$http" = 200 ] || fail "registry token request for $repo ($scope) answered HTTP $http"
  token=$(jq -r '.token // empty' "$work/token.json") || fail "registry token response for $repo is not JSON"
  rm -f "$work/token.json"
  [ -n "$token" ] || fail "registry token response for $repo has no token"
  echo "::add-mask::$token" >&2
}

# get_manifest <repo> <reference> <name>: writes $work/<name>.body and
# $work/<name>.headers and prints the HTTP status code. Fails when the
# request does not complete.
get_manifest() {
  local repo=$1 ref=$2 name=$3 http
  if ! http=$(printf 'header = "Authorization: Bearer %s"\n' "$token" \
    | curl -q -sS --max-time 60 -K - -H "Accept: $accept" \
      -o "$work/$name.body" -D "$work/$name.headers" -w '%{http_code}' \
      "$registry/v2/${repo}/manifests/${ref}"); then
    fail "manifest GET for $repo:$ref did not complete"
  fi
  echo "$http"
}

# header <name> <field>: the last value of a response header; fails if absent.
header() {
  local name=$1 field=$2 value
  value=$(grep -i "^${field}:" "$work/$name.headers" | tail -n 1 | cut -d: -f2- | tr -d ' \r') \
    || fail "response has no ${field} header"
  [ -n "$value" ] || fail "response has an empty ${field} header"
  echo "$value"
}

# classify <name> <image-id>: prints "same" when the fetched manifest is a
# single image manifest of that image and "different" for any other image or
# an index. Fails when the manifest cannot be inspected.
classify() {
  local name=$1 id=$2 digest computed media config
  digest=$(header "$name" docker-content-digest)
  [[ "$digest" == sha256:* ]] || fail "manifest digest $digest is not sha256"
  computed=$(sha256sum < "$work/$name.body" | cut -d' ' -f1) || fail "cannot hash the manifest"
  [ "sha256:$computed" = "$digest" ] || fail "manifest body does not match its digest $digest"
  media=$(jq -r '.mediaType // empty' "$work/$name.body") || fail "manifest is not JSON"
  if [ -z "$media" ]; then
    media=$(header "$name" content-type)
  fi
  case "$media" in
    application/vnd.oci.image.manifest.v1+json | application/vnd.docker.distribution.manifest.v2+json) ;;
    application/vnd.oci.image.index.v1+json | application/vnd.docker.distribution.manifest.list.v2+json)
      echo different
      return 0
      ;;
    *) fail "unexpected manifest media type $media" ;;
  esac
  config=$(jq -r '.config.digest // empty' "$work/$name.body") || fail "manifest is not JSON"
  [[ "$config" == sha256:* ]] || fail "manifest has no sha256 config digest"
  if [ "$digest" = "$id" ] || [ "$config" = "$id" ]; then
    echo same
  else
    echo different
  fi
}

command=${1:?command}
repo=${2:?repository}

case "$command" in
  state)
    tag=${3:?tag}
    id=${4:-}
    get_token "$repo" pull
    http=$(get_manifest "$repo" "$tag" tag)
    case "$http" in
      404) echo absent ;;
      200)
        verdict=different
        if [ -n "$id" ]; then
          verdict=$(classify tag "$id")
        fi
        if [ "$verdict" = same ]; then
          echo same
        else
          echo present
        fi
        ;;
      *) fail "manifest GET for $repo:$tag answered HTTP $http" ;;
    esac
    ;;
  promote)
    from=${3:?from tag}
    to=${4:?to tag}
    id=${5:?image id}
    get_token "$repo" pull,push
    http=$(get_manifest "$repo" "$from" from)
    [ "$http" = 200 ] || fail "manifest GET for $repo:$from answered HTTP $http"
    verdict=$(classify from "$id")
    [ "$verdict" = same ] || fail "$repo:$from is not the tested single image manifest"
    approved=$(header from docker-content-digest)
    media=$(jq -r '.mediaType // empty' "$work/from.body") || fail "manifest is not JSON"
    [ -n "$media" ] || media=$(header from content-type)

    # The registry has no conditional PUT: this check right before the write
    # only narrows the window. The serialized publisher is what keeps runs
    # of this workflow from overwriting a tag.
    http=$(get_manifest "$repo" "$to" target)
    [ "$http" = 404 ] || fail "manifest GET for $repo:$to answered HTTP $http right before the write; not writing"

    if ! http=$(printf 'header = "Authorization: Bearer %s"\n' "$token" \
      | curl -q -sS --max-time 60 -K - -X PUT -H "Content-Type: $media" \
        --data-binary @"$work/from.body" -o /dev/null -w '%{http_code}' \
        "$registry/v2/${repo}/manifests/${to}"); then
      fail "manifest PUT for $repo:$to did not complete"
    fi
    [ "$http" = 201 ] || fail "manifest PUT for $repo:$to answered HTTP $http"

    http=$(get_manifest "$repo" "$to" written)
    [ "$http" = 200 ] || fail "manifest GET for $repo:$to answered HTTP $http after the write"
    written=$(header written docker-content-digest)
    [ "$written" = "$approved" ] || fail "$repo:$to resolves to $written, not the approved $approved"
    echo "$approved"
    ;;
  *) fail "unknown command $command" ;;
esac
