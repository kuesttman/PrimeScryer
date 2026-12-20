#!/usr/bin/env bash
# Registry operations for the image publish path, through the OCI distribution
# API on ghcr.io. Decisions come from HTTP status codes, never from error text.
#
# Credentials come from GHCR_USER and GHCR_PASSWORD (the workflow token). The
# registry token is masked and never printed or put on a command line.
#
# Usage:
#   primescryer-ghcr.sh state <repo> <tag> [image-id]
#       Prints "absent" when the manifest GET answers 404, "same" when it
#       answers 200 and the manifest is the image with that local image ID
#       (manifest digest, config digest, or the linux/amd64 entry of an
#       index), and "present" when it answers 200 otherwise. Any other answer
#       fails.
#   primescryer-ghcr.sh digest <repo> <tag>
#       Prints the manifest digest of <tag>; fails unless the GET answers 200.
#   primescryer-ghcr.sh alias <repo> <from-tag> <to-tag>
#       Puts the exact manifest bytes of <from-tag> under <to-tag>, so both
#       tags resolve to one digest. Needs push access.
set -euo pipefail

: "${GHCR_USER:?}" "${GHCR_PASSWORD:?}"
registry=https://ghcr.io
accept="application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json"

work=$(mktemp -d)
cleanup() {
  rm -f "$work"/*
  rmdir "$work"
}
trap cleanup EXIT

token=""
get_token() {
  local repo=$1 scope=$2 http
  http=$(printf 'user = "%s:%s"\n' "$GHCR_USER" "$GHCR_PASSWORD" \
    | curl -sS --max-time 30 -K - -o "$work/token.json" -w '%{http_code}' \
      "$registry/token?service=ghcr.io&scope=repository:${repo}:${scope}")
  if [ "$http" != 200 ]; then
    echo "::error::registry token request for $repo ($scope) answered HTTP $http" >&2
    exit 1
  fi
  token=$(jq -r '.token // empty' "$work/token.json")
  rm -f "$work/token.json"
  if [ -z "$token" ]; then
    echo "::error::registry token response for $repo has no token" >&2
    exit 1
  fi
  echo "::add-mask::$token" >&2
}

# get_manifest <repo> <reference> <name>: writes $work/<name>.body and
# $work/<name>.headers, prints the HTTP status code.
get_manifest() {
  local repo=$1 ref=$2 name=$3
  printf 'header = "Authorization: Bearer %s"\n' "$token" \
    | curl -sS --max-time 60 -K - -H "Accept: $accept" \
      -o "$work/$name.body" -D "$work/$name.headers" -w '%{http_code}' \
      "$registry/v2/${repo}/manifests/${ref}"
}

header() {
  local name=$1 field=$2
  grep -i "^${field}:" "$work/$name.headers" | tail -n 1 | cut -d: -f2- | tr -d ' \r'
}

# same_image <repo> <name> <image-id>: whether the fetched manifest is that image.
same_image() {
  local repo=$1 name=$2 id=$3 digest media child http
  digest=$(header "$name" docker-content-digest)
  [ -n "$digest" ] && [ "$digest" = "$id" ] && return 0
  media=$(jq -r '.mediaType // empty' "$work/$name.body")
  [ -n "$media" ] || media=$(header "$name" content-type)
  case "$media" in
    application/vnd.oci.image.index.v1+json | application/vnd.docker.distribution.manifest.list.v2+json)
      for child in $(jq -r '.manifests[]? | select(.platform.os == "linux" and .platform.architecture == "amd64") | .digest' "$work/$name.body"); do
        [ "$child" = "$id" ] && return 0
        http=$(get_manifest "$repo" "$child" child)
        if [ "$http" != 200 ]; then
          echo "::error::manifest $child of the index answered HTTP $http" >&2
          exit 1
        fi
        [ "$(jq -r '.config.digest // empty' "$work/child.body")" = "$id" ] && return 0
      done
      ;;
    *)
      [ "$(jq -r '.config.digest // empty' "$work/$name.body")" = "$id" ] && return 0
      ;;
  esac
  return 1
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
        if [ -n "$id" ] && same_image "$repo" tag "$id"; then
          echo same
        else
          echo present
        fi
        ;;
      *)
        echo "::error::manifest GET for $repo:$tag answered HTTP $http" >&2
        exit 1
        ;;
    esac
    ;;
  digest)
    tag=${3:?tag}
    get_token "$repo" pull
    http=$(get_manifest "$repo" "$tag" tag)
    if [ "$http" != 200 ]; then
      echo "::error::manifest GET for $repo:$tag answered HTTP $http" >&2
      exit 1
    fi
    digest=$(header tag docker-content-digest)
    if [[ "$digest" != sha256:* ]]; then
      echo "::error::no manifest digest for $repo:$tag" >&2
      exit 1
    fi
    echo "$digest"
    ;;
  alias)
    from=${3:?from tag}
    to=${4:?to tag}
    get_token "$repo" pull,push
    http=$(get_manifest "$repo" "$from" from)
    if [ "$http" != 200 ]; then
      echo "::error::manifest GET for $repo:$from answered HTTP $http" >&2
      exit 1
    fi
    media=$(header from content-type)
    http=$(printf 'header = "Authorization: Bearer %s"\n' "$token" \
      | curl -sS --max-time 60 -K - -X PUT -H "Content-Type: $media" \
        --data-binary @"$work/from.body" -o /dev/null -w '%{http_code}' \
        "$registry/v2/${repo}/manifests/${to}")
    if [ "$http" != 201 ]; then
      echo "::error::manifest PUT for $repo:$to answered HTTP $http" >&2
      exit 1
    fi
    ;;
  *)
    echo "::error::unknown command $command" >&2
    exit 1
    ;;
esac
