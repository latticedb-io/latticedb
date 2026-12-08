#!/bin/sh
# The database lives in /data and the dev profile applies; the rest of the
# command line is the user's.
exec latticedb-cli --host /data --profile dev "$@"
