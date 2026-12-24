#!/bin/sh
# Starts Garage, a small store that speaks S3, in Docker for the tests of files.
#
#   scripts/garage.sh 55460
#   export TEST_S3_URL=http://127.0.0.1:55460
#
# `docker rm --force bellhop-garage` ends it. The key is public, so nothing real
# belongs there.
set -eu
cd "$(dirname "$0")/.."

docker run --detach --name bellhop-garage --publish "127.0.0.1:$1:3900" \
    --volume "$PWD/scripts/garage.toml:/etc/garage.toml:ro" \
    --env GARAGE_DEFAULT_BUCKET=bellhop \
    --env GARAGE_DEFAULT_ACCESS_KEY=GK000000000000000000000001 \
    --env GARAGE_DEFAULT_SECRET_KEY=0000000000000000000000000000000000000000000000000000000000000001 \
    dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013 \
    /garage server --single-node --default-bucket

tries=0
until curl --silent --output /dev/null "http://127.0.0.1:$1"; do
    tries=$((tries + 1))
    if [ "$tries" -gt 60 ]; then
        docker logs --tail 20 bellhop-garage >&2
        exit 1
    fi
    sleep 0.5
done
# Each test has a bucket of its own.
docker exec bellhop-garage /garage key allow --create-bucket GK000000000000000000000001 >/dev/null 2>&1
