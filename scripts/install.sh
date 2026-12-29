#!/bin/sh
# Installs the programs in this release folder for the current user.
#
# Copies every program next to this script to ~/.local/bin and marks it
# executable. Needs no root rights.
#
#   ./install.sh              install
#   ./install.sh --dry-run    show what would be done; write nothing
#   ./install.sh --uninstall  remove the programs this release ships
#
# Nothing in this script is specific to one tool, so the same file can ship
# in the release of any of them.
#
# POSIX sh, not bash: the release binary is static and also runs on distros
# that have no bash, such as Alpine.
set -eu

usage() {
    cat <<'EOF'
Usage: ./install.sh [--dry-run] [--uninstall]

  (no option)   Copy the programs next to this script to ~/.local/bin.
  --dry-run     Show what would be done. Write nothing.
  --uninstall   Remove the programs this release ships from ~/.local/bin.
  -h, --help    Show this text.
EOF
}

fail() {
    # One readable line for the person installing.
    echo "Error: $1" >&2
    exit 1
}

dry_run=0
uninstall=0
for arg in "$@"; do
    case "$arg" in
        --dry-run | -n) dry_run=1 ;;
        --uninstall) uninstall=1 ;;
        -h | --help) usage; exit 0 ;;
        *)
            echo "Error: unknown option '$arg'." >&2
            usage >&2
            exit 2
            ;;
    esac
done

[ -n "${HOME:-}" ] || fail 'HOME is not set, so there is nowhere to install to.'
bin_dir="$HOME/.local/bin"

# The folder this script is in, however it was started.
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

# True if the file starts with the ELF magic number, which is how a Linux
# program is told apart from the README next to it. Not the execute bit: an
# unpack through a Windows share or a zip loses that bit.
is_elf() {
    [ "$(od -An -tx1 -N4 "$1" 2>/dev/null | tr -d ' \n')" = '7f454c46' ]
}

# The programs next to this script: what this release ships. Kept in the
# positional parameters, because POSIX sh has no arrays.
set --
for f in "$here"/*; do
    [ -f "$f" ] || continue
    is_elf "$f" || continue
    set -- "$@" "$f"
done
[ $# -gt 0 ] || fail "No program next to $here/$(basename -- "$0"). Run this script from the unpacked release folder, not from the source repo."

# A half-written copy must not stay behind if the copy fails.
tmp=''
trap '[ -z "$tmp" ] || rm -f -- "$tmp"' EXIT

install_release() {
    echo "Installing to $bin_dir"

    if [ ! -d "$bin_dir" ]; then
        if [ "$dry_run" -eq 1 ]; then
            echo "  would create $bin_dir"
        else
            mkdir -p -- "$bin_dir"
        fi
    fi

    for f in "$@"; do
        name=$(basename -- "$f")
        dest="$bin_dir/$name"
        if [ "$dry_run" -eq 1 ]; then
            echo "  would copy $name"
            continue
        fi
        # Copy to a temporary name, then rename. A rename replaces a program
        # that is running; a plain copy over it fails with "Text file busy".
        tmp="$dest.new.$$"
        cp -- "$f" "$tmp"
        chmod 755 -- "$tmp"
        mv -f -- "$tmp" "$dest"
        tmp=''
        echo "  copied $name"
    done

    echo
    if [ "$dry_run" -eq 1 ]; then
        echo 'Dry run: nothing was changed.'
        return
    fi

    first=$(basename -- "$1")
    case ":${PATH:-}:" in
        *":$bin_dir:"*)
            echo "Done. Run: $first --version"
            ;;
        *)
            # Not added automatically: which startup file is correct depends
            # on the shell, and this script does not edit files it did not make.
            echo "Done, but $bin_dir is not on your PATH."
            echo 'Add this line to ~/.profile (or the startup file of your shell):'
            echo "    export PATH=\"\$HOME/.local/bin:\$PATH\""
            echo "Then open a new terminal and run: $first --version"
            ;;
    esac
}

uninstall_release() {
    echo "Uninstalling from $bin_dir"

    for f in "$@"; do
        name=$(basename -- "$f")
        dest="$bin_dir/$name"
        if [ ! -e "$dest" ]; then
            echo "  $name is not installed"
        elif [ "$dry_run" -eq 1 ]; then
            echo "  would delete $name"
        else
            rm -f -- "$dest"
            echo "  deleted $name"
        fi
    done

    # ~/.local/bin is shared with other tools, so the folder stays.
    echo
    if [ "$dry_run" -eq 1 ]; then
        echo 'Dry run: nothing was changed.'
    else
        echo 'Done.'
    fi
}

if [ "$uninstall" -eq 1 ]; then
    uninstall_release "$@"
else
    install_release "$@"
fi
