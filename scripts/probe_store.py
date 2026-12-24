#!/usr/bin/env python3
"""Asks an S3-compatible store what its signed links refuse.

    BELLHOP_ACCESS_KEY=... BELLHOP_SECRET_KEY=... \\
        scripts/probe_store.py https://s3.eu-central-1.amazonaws.com eu-central-1 my-test-bucket

A store that strangers may use has to say REFUSED in every row marked with a
star. One that takes a second upload lets a device change a finished file for as
long as an old link works, and it takes more room when it keeps old versions. The
script writes a few small objects below `probe-<random>/` and deletes them. Only
Python's own library is needed.
"""

import base64
import hashlib
import hmac
import http.client
import os
import secrets
import sys
import time
import urllib.parse
from datetime import UTC, datetime

DAY = 86_400


def quote(text, safe="-_.~"):
    return urllib.parse.quote(text, safe=safe)


class Store:
    def __init__(self, endpoint, region, bucket, key, secret):
        self.url = urllib.parse.urlsplit(endpoint)
        self.region, self.bucket, self.key, self.secret = region, bucket, key, secret

    def link(self, method, path, headers=None, seconds=DAY, query=None):
        """Signature version 4 in the query, with every given header signed."""
        now = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
        scope = f"{now[:8]}/{self.region}/s3/aws4_request"
        signed = {"host": self.url.netloc} | (headers or {})
        names = ";".join(sorted(signed))
        path = quote(f"/{self.bucket}/{path}", safe="/-_.~")
        query = dict(query or {}) | {
            "X-Amz-Algorithm": "AWS4-HMAC-SHA256",
            "X-Amz-Credential": f"{self.key}/{scope}",
            "X-Amz-Date": now,
            "X-Amz-Expires": str(seconds),
            "X-Amz-SignedHeaders": names,
        }
        text = "&".join(f"{quote(k)}={quote(v)}" for k, v in sorted(query.items()))
        lines = "".join(f"{k}:{signed[k]}\n" for k in sorted(signed))
        request = f"{method}\n{path}\n{text}\n{lines}\n{names}\nUNSIGNED-PAYLOAD"
        digest = hashlib.sha256(request.encode()).hexdigest()
        key = f"AWS4{self.secret}".encode()
        for part in (now[:8], self.region, "s3", "aws4_request"):
            key = hmac.digest(key, part.encode(), "sha256")
        to_sign = f"AWS4-HMAC-SHA256\n{now}\n{scope}\n{digest}"
        signature = hmac.digest(key, to_sign.encode(), "sha256").hex()
        return f"{path}?{text}&X-Amz-Signature={signature}"

    def send(self, method, link, headers=None, body=b"", chunked=False):
        kind = (
            http.client.HTTPSConnection
            if self.url.scheme == "https"
            else http.client.HTTPConnection
        )
        connection = kind(self.url.netloc, timeout=30)
        try:
            connection.putrequest(method, link, skip_accept_encoding=True)
            headers = dict(headers or {})
            if chunked:
                headers.pop("content-length", None)
                headers["transfer-encoding"] = "chunked"
                body = b"%x\r\n%s\r\n0\r\n\r\n" % (len(body), body)
            for name, value in headers.items():
                connection.putheader(name, value)
            connection.endheaders()
            connection.send(body)
            answer = connection.getresponse()
            return answer.status, answer.read().decode(errors="replace")
        except (OSError, http.client.HTTPException) as error:
            return 0, f"{type(error).__name__}: {error}"
        finally:
            connection.close()

    def do(self, method, path, query=None, body=b""):
        return self.send(method, self.link(method, path, query=query), body=body)


def headers_for(body):
    return {
        "content-length": str(len(body)),
        "if-none-match": "*",
        "x-amz-checksum-sha256": base64.b64encode(
            hashlib.sha256(body).digest()
        ).decode(),
    }


# What a store may answer to an upload that does not fit its link. Any other
# error can come from the way there, or from a store that is busy.
REFUSALS = (400, 403, 409, 411, 412)


def error_code(answer):
    status, text = answer
    code = text.partition("<Code>")[2].partition("</Code>")[0]
    message = text.partition("<Message>")[2].partition("</Message>")[0]
    return f"{status} {code} {message}".strip() if code else f"{status} {text[:150]}"


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    store = Store(
        *sys.argv[1:4],
        os.environ["BELLHOP_ACCESS_KEY"],
        os.environ["BELLHOP_SECRET_KEY"],
    )
    folder = f"probe-{secrets.token_hex(8)}"
    right, other = secrets.token_bytes(5000), secrets.token_bytes(5000)
    good = headers_for(right)
    bad, paths = [], []

    def new_path():
        paths.append(f"{folder}/{secrets.token_hex(4)}")
        return paths[-1]

    def attempt(title, sent, body, *, star=True, first=None, signed=good, seconds=900, **more):
        """Tries one upload through a new link, and looks at what is stored."""
        path = new_path()
        link = store.link("PUT", path, signed, seconds=seconds)
        if first is not None:
            status = store.send("PUT", link, good, first)[0]
            if status != 200:
                sys.exit(f"the store did not take a right upload: {status}")
        if seconds == 1:
            time.sleep(3)
        answer = store.send("PUT", link, sent, body, **more)
        there = {200: True, 404: False}.get(store.do("HEAD", path)[0])
        taken = 200 <= answer[0] < 300 or there is (first is None)
        if not taken and (there is None or answer[0] not in REFUSALS):
            sys.exit(f"{title}: that says nothing about the store: {error_code(answer)}")
        refused = not taken
        if star and not refused:
            bad.append(title)
        word = "REFUSED" if refused else "TAKEN  "
        print(f"{'*' if star else ' '} {word} {title}\n            {error_code(answer)}")

    try:
        attempt("the right part", good, right, star=False)
        print()
        short, long = right[:4000], right + b"more"
        # The hash is that of the bytes that come, or it would refuse them already.
        for title, body in (("shorter", short), ("longer", long)):
            link_for = headers_for(body) | {"content-length": "5000"}
            attempt(f"{title}, and says so", headers_for(body), body, signed=link_for)
            attempt(f"{title}, no length", link_for, body, signed=link_for, chunked=True)
        attempt("another content of the same length", good, other)
        attempt("another content, with its own hash", headers_for(other), other)
        without = {k: v for k, v in good.items() if k != "x-amz-checksum-sha256"}
        attempt("another content, without a hash", without, other)
        attempt("a second upload", good, right, first=right)
        without = {k: v for k, v in good.items() if k != "if-none-match"}
        attempt("a second upload, without If-None-Match", without, right, first=right)

        attempt("an expired link", good, right, seconds=1)
    finally:
        print("\nDeleting:")
        status, text = store.do(
            "GET", "", query={"list-type": "2", "prefix": f"{folder}/"}
        )
        keys = [part.partition("</Key>")[0] for part in text.split("<Key>")[1:]]
        others = set(keys) - set(paths)
        print(f"  list by prefix: {status}, {len(keys)} objects, {len(others)} of others")
        # Only what this script made, whatever the store lists.
        for path in paths:
            status = store.do("DELETE", path)[0]
            if status not in (200, 204, 404):
                print(f"  {path} could not be deleted: {status}")
        status, text = store.do(
            "GET", "", query={"list-type": "2", "prefix": f"{folder}/"}
        )
        print(f"  left after the deletes: {text.count('<Key>')}")
    versions = "<Status>" in store.do("GET", "", query={"versioning": ""})[1]
    print(f"  keeps old versions: {'yes' if versions else 'no'}")

    again = "a second upload"
    if bad == [again] and not versions:
        sys.exit(f"\nThis store takes {again}. It has no versions, so that takes no room.")
    if bad:
        sys.exit("\nNot for a server with strangers on it. It took: " + "; ".join(bad))
    print("\nThis store refuses all of it.")


if __name__ == "__main__":
    main()
