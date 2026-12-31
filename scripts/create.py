#!/usr/bin/env python3
"""Makes an account with the folder example where nobody sits, and types the
words that it asks for. Version 0.2 of the example did not ask.

    scripts/create.py <the folder example> create <folder> <server> <invite>
"""

import re
import subprocess
import sys


def create(command, **options):
    pipes = {"stdin": subprocess.PIPE, "stdout": subprocess.PIPE, "text": True}
    with subprocess.Popen(command, **pipes, **options) as program:
        words = []
        for line in program.stdout:
            print(line, end="", flush=True)
            if len(line.split()) == 24:
                words = line.split()
            if asked := re.fullmatch(r"Type word (\d+):\n", line):
                program.stdin.write(words[int(asked[1]) - 1] + "\n")
                program.stdin.flush()
            if line == "An empty line gives up:\n":
                # There is no other invite here, so this is an error.
                program.stdin.close()
    if program.returncode:
        sys.exit(program.returncode)


if __name__ == "__main__":
    create(sys.argv[1:])
