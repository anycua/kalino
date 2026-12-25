#!/bin/sh
# Kalino on this Linux desktop (or Mac) in one line, its compiled programs:
#     curl -LsSf <this file's raw address> | sh
# It finds this system's newest package in the release's SHA256SUMS, downloads it, checks it against its SHA-256,
# unpacks it into ~/.local/share/kalino/<version>/ and points ~/.local/bin/kalino at it. When ~/.local/bin is not on
# PATH (a Mac's own PATH lacks it), a line in the shell's profile puts it there. No root; run it again to update, or to
# mend an install that lost a file (the link moves to the new version in one step, the old version stays until removed).
# To remove Kalino: delete ~/.local/bin/kalino and the version folders in ~/.local/share/kalino/ (its settings are in
# ~/.config/kalino/), and that line.
#   KALINO_FROM   where the release is: a URL or a folder with SHA256SUMS and the packages (GitHub's latest release
#                 by default)
#   KALINO_BIN    where the kalino link goes (~/.local/bin by default)
#   KALINO_NO_MODIFY_PATH   set: no profile is changed
set -eu

FROM=${KALINO_FROM:-https://github.com/anycua/kalino/releases/latest/download}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}/kalino
BIN=${KALINO_BIN:-$HOME/.local/bin}
RECORD=installed.txt            # in an install's folder: its package's SHA-256, then the files it put there

say() { printf '%s\n' "$*"; }
fail() { say "$*" >&2; exit 1; }

# a file of the release, to stdout
get() {
    case $FROM in
        http://*|https://*)
            if command -v curl > /dev/null 2>&1; then curl -fsSL "$FROM/$1"
            elif command -v wget > /dev/null 2>&1; then wget -qO- "$FROM/$1"
            else fail "Kalino's installer needs curl or wget."
            fi ;;
        *) cat "$FROM/$1" ;;
    esac
}

sha256() {
    if command -v sha256sum > /dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

# Whether the folder $1 holds all that the package with the SHA-256 $2 put there: what it wrote down, every file of it.
whole() {
    [ -f "$1/$RECORD" ] || return 1
    first=1
    while IFS= read -r file; do
        if [ "$first" = 1 ]; then
            [ "$file" = "$2" ] || return 1
            first=0
        else
            [ -f "$1/$file" ] || return 1
        fi
    done < "$1/$RECORD"
    [ "$first" = 0 ]
}

# Puts $BIN on the PATH of every terminal opened from now on, by a line in the file this user's shell reads as it starts
# (not a second time where the line is), and says how to go on.
on_path() {
    dir=$BIN
    case $BIN in "$HOME"/*) dir="\$HOME${BIN#"$HOME"}" ;; esac
    line="export PATH=\"$dir:\$PATH\""
    case ${SHELL:-} in
        */zsh) file=${ZDOTDIR:-$HOME}/.zshrc ;;
        */bash)
            file=$HOME/.bashrc
            if [ "$(uname -s)" = Darwin ]; then     # a Mac's terminal opens a login shell, which reads the first of these
                file=$HOME/.bash_profile
                for f in .bash_profile .bash_login .profile; do
                    if [ -e "$HOME/$f" ]; then file=$HOME/$f; break; fi
                done
            fi ;;
        */fish)
            file=${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/kalino.fish
            line="set -gx PATH \"$dir\" \$PATH" ;;
        *) file=$HOME/.profile ;;
    esac
    if [ -z "${KALINO_NO_MODIFY_PATH:-}" ]; then
        if grep -qsxF -- "$line" "$file" || {
            mkdir -p "${file%/*}" && {
                [ ! -s "$file" ] || say ""           # after a last line with no end, too
                say "# where the kalino command is"
                say "$line"
            } >> "$file"
        } 2> /dev/null; then
            say "A line in $file puts $BIN on your PATH."
            say "Open a new terminal window and run: kalino"
            say "Or start it in this one: $BIN/kalino"
            return
        fi
    fi
    say "$BIN is not on your PATH: add it (for example: $line in your shell's profile), then run: kalino"
}

# All of it in one function, called on the last line: a download cut short runs nothing.
main() {
    machine=$(uname -m)
    if [ "$(uname -s)" = Darwin ]; then
        version=$(sw_vers -productVersion 2> /dev/null || true)
        major=${version%%.*}
        case $major in ''|*[!0-9]*) major=0 ;; esac     # a version that cannot be read counts as too old
        [ "$major" -ge 15 ] || fail "Kalino needs macOS 15 or later; this Mac has ${version:-an unknown version}."
        # a shell under Rosetta 2 says x86_64 on Apple silicon, where the Mac's own programs run as they are
        if [ "$machine" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2> /dev/null || true)" = 1 ]; then
            machine=arm64
        fi
    fi
    case "$(uname -s)-$machine" in
        Linux-x86_64|Linux-amd64) platform=linux-x86_64 ;;
        Linux-aarch64|Linux-arm64) platform=linux-aarch64 ;;
        Darwin-arm64) platform=macos-arm64 ;;
        Darwin-*) fail "Kalino's Mac programs are built for Apple silicon; this Mac is $machine." ;;
        *) fail "Kalino runs on Linux (x86_64 or aarch64) and Macs with Apple silicon; this is $(uname -s) $machine." ;;
    esac
    if [ "$platform" != macos-arm64 ]; then          # the programs are built against glibc 2.28
        glibc=$(getconf GNU_LIBC_VERSION 2> /dev/null | cut -d' ' -f2)
        major=${glibc%%.*} minor=${glibc#*.}
        minor=${minor%%.*}
        case "$major$minor" in ''|*[!0-9]*) fail "Kalino needs glibc 2.28 or later; this system has none that says so." ;; esac
        if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -lt 28 ]; }; then
            fail "Kalino needs glibc 2.28 or later; this system has $glibc."
        fi
    fi
    mkdir -p "$DATA" "$BIN"
    work=$(mktemp -d)
    # what this run made goes however it ends: dash runs an EXIT trap on exit alone, so a signal exits first
    trap 'rm -rf "$work" ${stage:+"$stage"} ${aside:+"$aside"}' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    get SHA256SUMS > "$work/SHA256SUMS" || fail "No release at $FROM (its SHA256SUMS could not be read)."
    # the newest version: SHA256SUMS goes by name, where 0.10.0 comes before 0.9.0. Each line is sorted by its version
    # alone, every part of it a number of nine digits and the parts it lacks zeros, so 1.2 < 1.2.1 and 1.9.9 < 1.10
    line=$(grep -E "  kalino-[0-9]+(\.[0-9]+)+-$platform\.tar\.xz\$" "$work/SHA256SUMS" \
           | awk '{ v = $2; sub(/^kalino-/, "", v); sub(/-.*$/, "", v); n = split(v, part, ".")
                    key = ""; for (i = 1; i <= 8; i++) key = key sprintf("%09d", i <= n ? part[i] : 0)
                    print key " " $0 }' \
           | LC_ALL=C sort | tail -1 | cut -d' ' -f2-)
    [ -n "$line" ] || fail "The release at $FROM has no package for $platform."
    want=${line%%  *}
    package=${line#*  }
    version=${package#kalino-}
    version=${version%-"$platform".tar.xz}
    case $version in ''|*[!0-9.]*) fail "The release at $FROM names its package oddly: $package" ;; esac
    if whole "$DATA/$version" "$want"; then
        say "Kalino $version is already here."
    else
        case $FROM in
            http://*|https://*) say "Downloading Kalino $version for $platform..." ;;
            *) say "Installing Kalino $version for $platform from $FROM..." ;;
        esac
        get "$package" > "$work/$package" || fail "$package could not be downloaded from $FROM."
        [ "$(sha256 "$work/$package")" = "$want" ] || fail "$package did not come as the release has it (its SHA-256 differs)."
        # unpacked beside where it goes, on the same disk, then put in place by a rename: a run cut short leaves no
        # folder half made, as a move from the system's temporary folder (another disk, often) would
        stage=$(mktemp -d "$DATA/.unpacking-XXXXXX")
        tar -xJf "$work/$package" -C "$stage" || fail "$package could not be unpacked (tar with xz is needed)."
        unpacked="$stage/kalino-$version-$platform"
        { say "$want"; (cd "$unpacked" && find . -type f ! -name "$RECORD" | sed 's|^\./||' | sort); } > "$unpacked/$RECORD"
        if [ -e "$DATA/$version" ]; then                # an install there before, one that lost a file: gone at the end
            aside=$(mktemp -d "$DATA/.replaced-XXXXXX")
            mv "$DATA/$version" "$aside/"
        fi
        if ! mv "$unpacked" "$DATA/$version"; then
            [ -z "${aside:-}" ] || mv "$aside/$version" "$DATA/$version"      # as it was
            fail "Kalino could not be put in $DATA/$version."
        fi
    fi
    if [ -e "$BIN/kalino" ] || [ -L "$BIN/kalino" ]; then
        case $(readlink "$BIN/kalino" 2> /dev/null || true) in
            "$DATA"/*) ;;                     # an earlier version of this install
            *) say "$BIN/kalino was another kalino (installed some other way): it now runs this one." ;;
        esac
    fi
    ln -sf "$DATA/$version/kalino" "$BIN/kalino.new"
    mv -f "$BIN/kalino.new" "$BIN/kalino"
    say "Kalino $version is in $DATA/$version, and $BIN/kalino runs it."
    case ":$PATH:" in
        *":$BIN:"*) say "Run: kalino" ;;
        *) on_path ;;
    esac
}

main "$@"
