#!/usr/bin/env bash
set -euo pipefail

fail() {
    printf 'termnav: %s\n' "$*" >&2
    exit 1
}

add_path_block() {
    local profile=$1
    if [[ -f $profile ]] && grep -Fxq '# Termnav PATH' "$profile"; then
        return
    fi
    printf '\n# Termnav PATH\n%s\n' "$2" >> "$profile"
}

read_version() {
    local reported
    if reported=$("$1" --version 2>/dev/null) && [[ $reported =~ ^termnav\ ($2)$ ]]; then
        printf '%s' "${reported#termnav }"
    fi
}

configure_path() {
    # Expand HOME and PATH when the user's shell reads its startup file.
    # shellcheck disable=SC2016
    local bash_path='case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH";; esac'
    local profile shell=${SHELL:-bash}

    case ${shell##*/} in
        fish)
            local fish_config=${XDG_CONFIG_HOME:-"$HOME/.config"}/fish/conf.d
            mkdir -p -- "$fish_config"
            # shellcheck disable=SC2016
            add_path_block "$fish_config/termnav.fish" \
                'contains -- "$HOME/.local/bin" $PATH; or set -gx PATH "$HOME/.local/bin" $PATH'
            ;;
        zsh)
            add_path_block "${ZDOTDIR:-"$HOME"}/.zshrc" "$bash_path"
            ;;
        *)
            # Login profiles may source .bashrc and add the directory themselves.
            add_path_block "$HOME/.bashrc" "if ! shopt -q login_shell; then $bash_path; fi"
            for profile in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
                [[ ! -f $profile ]] || break
            done
            add_path_block "$profile" "$bash_path"
            ;;
    esac
}

main() {
    local requested='' latest_url installed='' selected newest
    local other other_version lock_fd
    local version_pattern='(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
    local releases=https://github.com/plp-lang/termnav/releases
    local asset=termnav-x86_64-unknown-linux-gnu
    local bin_dir=$HOME/.local/bin
    local -a download=(curl --fail --silent --show-error --location --retry 2 --proto '=https')

    if (( $# )); then
        if [[ $# == 1 && ( $1 == --help || $1 == -h ) ]]; then
            printf 'Usage: install.sh [--version X.Y.Z]\n'
            return
        fi
        [[ $# == 2 && $1 == --version ]] || fail 'Usage: install.sh [--version X.Y.Z]'
        requested=${2#v}
        [[ $requested =~ ^$version_pattern$ ]] || fail 'Version must be X.Y.Z or vX.Y.Z.'
    fi
    [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'This installer requires Linux x86_64.'

    selected=$requested
    if [[ -z $selected ]]; then
        latest_url=$("${download[@]}" --output /dev/null --write-out '%{url_effective}' "$releases/latest") \
            || fail 'Could not check the latest release.'
        selected=${latest_url#"$releases/tag/v"}
        [[ $selected =~ ^$version_pattern$ ]] || fail 'No stable release was found.'
    fi

    local lock_dir=$HOME/.local/state/termnav
    mkdir -p -- "$lock_dir"
    exec {lock_fd}>"$lock_dir/install.lock"
    flock -n "$lock_fd" || fail 'Could not lock the installation. Retry after any other installer finishes.'

    if [[ -x $bin_dir/termnav ]]; then
        installed=$(read_version "$bin_dir/termnav" "$version_pattern")
    fi
    if [[ -z $requested ]]; then
        if [[ -n $installed ]]; then
            selected=$(printf '%s\n' "$installed" "$selected" | LC_ALL=C sort -V | tail -n 1)
        fi
        other=$(type -P termnav || true)
        if [[ $other != "$bin_dir/termnav" && -x $other ]]; then
            other_version=$(read_version "$other" "$version_pattern")
            if [[ -n $other_version && $other_version != "$selected" ]]; then
                newest=$(printf '%s\n' "$other_version" "$selected" | LC_ALL=C sort -V | tail -n 1)
                if [[ $newest == "$other_version" ]]; then
                    printf 'Keeping newer Termnav %s on PATH.\n' "$other_version"
                    return
                fi
            fi
        fi
    fi

    if [[ $installed != "$selected" ]]; then
        mkdir -p -- "$bin_dir"
        staging=$(mktemp -d -- "$bin_dir/.termnav.XXXXXXXX")
        trap 'rm -rf -- "$staging"' EXIT
        local url=$releases/download/v$selected/$asset
        "${download[@]}" --output "$staging/checksum" "$url.sha256" \
            || fail "Could not download the checksum for v$selected."
        "${download[@]}" --output "$staging/termnav" "$url" \
            || fail "Could not download Termnav v$selected."

        local expected actual downloaded_version
        expected=$(< "$staging/checksum")
        actual=$(sha256sum -- "$staging/termnav")
        [[ $expected =~ ^[[:xdigit:]]{64}$ && ${expected,,} == "${actual%% *}" ]] \
            || fail 'SHA-256 checksum mismatch.'
        chmod 755 -- "$staging/termnav"
        if ! downloaded_version=$("$staging/termnav" --version) || [[ $downloaded_version != "termnav $selected" ]]; then
            fail 'The downloaded executable could not report the expected version.'
        fi
        mv -fT -- "$staging/termnav" "$bin_dir/termnav"
        printf 'Installed Termnav %s in %s.\n' "$selected" "$bin_dir"
    else
        printf 'Termnav %s is already installed.\n' "$installed"
    fi

    configure_path
    printf 'Open a new terminal and run termnav --version.\n'
}

main "$@"
