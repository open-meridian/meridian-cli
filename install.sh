#!/bin/sh
# Install meridian, the Open Meridian CLI (spec/the-cli, ruling 8):
#
#   curl -fsSL https://raw.githubusercontent.com/open-meridian/meridian-cli/main/install.sh | sh
#
# Downloads this machine's binary from the latest GitHub release, checks it
# against the .sha256 published beside it, and puts it in ~/.local/bin, with
# its third-party notices beside it (meridian.THIRD_PARTY_NOTICES). No sudo,
# and nothing outside that directory. Afterwards `meridian upgrade` moves both
# to a newer release and `meridian uninstall` removes them.
#
# On macOS, with a person at a terminal, it then runs `meridian authority
# trust`: this machine's own certificate authority, which signs a local
# deployment's HTTPS, made, said what it is for, and trusted only if they say
# yes -- the login keychain, and NODE_EXTRA_CA_CERTS for apps such as the
# Claude app. Its answers come from the terminal, since through `curl | sh`
# standard input is this script. With nobody to ask, it is skipped, and
# `meridian up` asks instead.
#
# Settings, all optional:
#   MERIDIAN_INSTALL_DIR  where it goes (default: ~/.local/bin)
#   MERIDIAN_VERSION      a release, e.g. 0.2.0 (default: the latest)
#   MERIDIAN_RELEASES     a mirror of the releases, over https
#
# The checksum catches a broken download, not a compromised release: both
# come from the same place. Signing is a gap the spec names.
#
# Everything is inside main(), called on the last line, so a download cut off
# part way runs nothing.

set -eu

main() {
    releases="${MERIDIAN_RELEASES:-https://github.com/open-meridian/meridian-cli/releases}"
    releases="${releases%/}"
    dir="${MERIDIAN_INSTALL_DIR:-${HOME}/.local/bin}"

    case "$releases" in
        https://*) ;;
        http://127.0.0.1:* | http://localhost:* | http://127.0.0.1/* | http://localhost/*) ;;
        *) fail "MERIDIAN_RELEASES is ${releases}: releases come over https://" ;;
    esac
    command -v curl >/dev/null 2>&1 || fail "this needs curl"

    os="$(uname -s)"
    target="$(target_of "$os" "$(uname -m)")"
    name="meridian-${target}"

    if [ -n "${MERIDIAN_VERSION:-}" ]; then
        tag="v${MERIDIAN_VERSION#v}"
    else
        # GitHub answers /releases/latest with a redirect to its tag: a page,
        # not the API, so no rate limit a shared address could run out of.
        landed="$(curl -fsSL -o /dev/null -w '%{url_effective}' "${releases}/latest")" ||
            fail "could not reach ${releases}"
        case "$landed" in
            */releases/tag/*) tag="${landed##*/releases/tag/}" ;;
            *) fail "${releases} has no release published yet" ;;
        esac
    fi

    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT
    say "Downloading meridian ${tag} for ${target}"
    curl -fsSL -o "${work}/${name}" "${releases}/download/${tag}/${name}" ||
        fail "there is no ${name} in ${tag}"
    curl -fsSL -o "${work}/${name}.sha256" "${releases}/download/${tag}/${name}.sha256" ||
        fail "${tag} has no checksum for ${name}"

    expected="$(awk '{ print $1; exit }' "${work}/${name}.sha256")"
    actual="$(sha256_of "${work}/${name}")"
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        fail "${name} is not what its checksum says; nothing was installed"
    fi
    # Its third-party notices, published beside it; a release from before
    # they were has none.
    got="$(curl -sSL -o "${work}/notices" -w '%{http_code}' "${releases}/download/${tag}/${name}.THIRD_PARTY_NOTICES")" ||
        fail "could not download ${name}.THIRD_PARTY_NOTICES from ${tag}; nothing was installed"
    case "$got" in
        200) notices=yes ;;
        404) notices= ;;
        *) fail "${tag}'s ${name}.THIRD_PARTY_NOTICES answered ${got}; nothing was installed" ;;
    esac

    mkdir -p "$dir" || fail "could not make ${dir}"
    chmod 755 "${work}/${name}"
    # Beside it first, then renamed: never half a binary where meridian was.
    mv "${work}/${name}" "${dir}/.meridian-install-$$" ||
        fail "could not write ${dir}; set MERIDIAN_INSTALL_DIR to a directory you own"
    # It runs here before it takes meridian's place: a system outside the
    # supported window (a macOS older than the release's floor) keeps what
    # it had.
    if ! "${dir}/.meridian-install-$$" --version >/dev/null 2>&1; then
        rm -f "${dir}/.meridian-install-$$"
        fail "${name} ${tag} does not run on this system; nothing was installed. The systems it runs on: https://github.com/open-meridian/meridian-cli#supported-systems"
    fi
    mv "${dir}/.meridian-install-$$" "${dir}/meridian"
    # Beside the binary they are for, whole, and never another release's.
    if [ -n "$notices" ]; then
        chmod 644 "${work}/notices"
        { mv "${work}/notices" "${dir}/.meridian-notices-$$" &&
            mv "${dir}/.meridian-notices-$$" "${dir}/meridian.THIRD_PARTY_NOTICES"; } ||
            fail "meridian ${tag} is installed at ${dir}/meridian, but its third-party notices could not be written to ${dir}/meridian.THIRD_PARTY_NOTICES"
    else
        rm -f "${dir}/meridian.THIRD_PARTY_NOTICES"
    fi

    say "Installed $("${dir}/meridian" --version) at ${dir}/meridian"
    case ":${PATH}:" in
        *":${dir}:"*) ;;
        *) say "${dir} is not on your PATH. Add it, in your shell's profile:
  export PATH=\"${dir}:\$PATH\"" ;;
    esac

    if [ "$os" = Darwin ]; then
        trust_here "${dir}/meridian"
    fi
}

# This machine's certificate authority, trusted if the person at the terminal
# says so. Never a reason for the install to fail: it is asked again later.
trust_here() {
    if (: </dev/tty) 2>/dev/null; then
        say ""
        "$1" authority trust </dev/tty ||
            say "Not trusted yet; \`meridian authority trust\` asks again."
    else
        say "\`meridian up\` asks to trust this machine's certificate authority when it first serves a deployment over HTTPS."
    fi
}

# The release binary for an OS and a machine, as `uname` names them.
target_of() {
    case "$1/$2" in
        Linux/x86_64 | Linux/amd64) echo x86_64-unknown-linux-musl ;;
        Linux/aarch64 | Linux/arm64) echo aarch64-unknown-linux-musl ;;
        Darwin/arm64) echo aarch64-apple-darwin ;;
        Darwin/x86_64)
            # A shell under Rosetta says x86_64 on Apple silicon; the native
            # binary is the one to have.
            if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
                echo aarch64-apple-darwin
            else
                echo x86_64-apple-darwin
            fi
            ;;
        *) fail "there is no meridian built for $1 on $2. There are: Linux on x86_64 and arm64 (on Windows, inside WSL2), macOS on Apple silicon and Intel" ;;
    esac
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{ print $1 }'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{ print $1 }'
    else
        fail "this needs sha256sum or shasum to check the download"
    fi
}

say() {
    printf '%s\n' "$*"
}

fail() {
    printf 'meridian install: %s\n' "$*" >&2
    exit 1
}

main "$@"
