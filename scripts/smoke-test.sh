#!/bin/sh

# Checks that a killport binary works on this system: it has to start, and to
# find and kill a program that listens on a port.
#
# Usage: scripts/smoke-test.sh <path-to-killport>
#
# Needs only sh and perl, so CI can run it on a very old Linux, on macOS, and in
# Git Bash on Windows.

set -eu

killport=$1
tmp=$(mktemp -d)
listener=

fail() {
    echo "Error: $1" >&2
    exit 1
}

cleanup() {
    [ -z "$listener" ] || kill "$listener" 2> /dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT

"$killport" --version

# Listens on a free port and writes down which one. If nothing has killed it
# after 20 seconds, it leaves a note and exits.
cat > "$tmp/listener.pl" << 'EOF'
use strict;
use IO::Socket::INET;

my $dir = shift;

sub note {
    my ($name, $text) = @_;
    open(my $file, ">", "$dir/$name.tmp") or die $!;
    print $file $text;
    close($file);
    rename("$dir/$name.tmp", "$dir/$name") or die $!;
}

my $listener = IO::Socket::INET->new(Listen => 1, LocalAddr => "127.0.0.1:0") or die $@;
note("port", $listener->sockport);
sleep 20;
note("survived", "yes");
EOF
perl "$tmp/listener.pl" "$tmp" &
listener=$!

tries=0
until [ -e "$tmp/port" ]; do
    tries=$((tries + 1))
    [ "$tries" -le 15 ] || fail "the test listener did not start"
    sleep 1
done
port=$(cat "$tmp/port")

"$killport" "$port" || fail "killport did not kill the listener on port $port"
wait "$listener" || true
listener=
[ ! -e "$tmp/survived" ] || fail "the listener on port $port is still running"

echo "OK: this killport works here"
