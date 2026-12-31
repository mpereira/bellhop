#!/usr/bin/env python3
"""Does what docs/deploy.md says, and syncs through the server that comes out.

    scripts/package.sh
    cargo build -p bellhop-sync --example folder
    scripts/try_deploy.py "With Docker"      or "Without Docker"

With `--released` at the end it downloads the published files, as a reader does.
Then it needs no scripts/package.sh, and the example comes from
.github/scripts/released_folder.sh.

It changes the computer, as the guide does, so run it only on one that can be
thrown away, such as a runner of GitHub. It runs each block of commands, writes
each block of settings into its file, and expects each block of output. What it
does in another way is in `Trial.instead`.
"""

import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from create import create

ROOT = Path(__file__).resolve().parent.parent
DEVICE = ROOT / "target/debug/examples/folder"
VERSION = re.search(r'version = "(.+)"', (ROOT / "crates/bellhop-server/Cargo.toml").read_text())[1]
RELEASED = "--released" in sys.argv
PASSWORD = "the-password-of-the-database"
STORE_SECRET = "0" * 63 + "1"
OVERRIDE = f"""
services:
  # Some runners of GitHub have a program of their own on 127.0.0.2:443.
  web:
    ports: !override ["127.0.0.1:80:80", "127.0.0.1:443:443"]
  # The address of a store is the same for a device and for the server. Here
  # that is localhost, so the containers find the computer under this name too.
  server: &here
    extra_hosts: ["localhost:host-gateway"]
  purge: *here
  store:
    extends: {{file: {ROOT}/docker-compose.yml, service: store}}
    ports: !override ["3900:3900"]
volumes:
  files:
"""
POSTGRES = "docker exec -i bellhop-postgres"


def run(command, **options):
    if isinstance(command, str):
        command = ["bash", "-eo", "pipefail", "-c", command]
    return subprocess.run(command, check=True, text=True, stdout=subprocess.PIPE, **options).stdout


class Trial:
    def __init__(self, way):
        self.docker = way == "With Docker"
        self.home = self.here = Path(tempfile.mkdtemp())
        guide = (ROOT / "docs/deploy.md").read_text()
        assert f"\nversion={VERSION}\n" in guide, "the guide installs another version"
        part = guide.split(f"\n## {way}\n")[1].split("\n## ")[0]
        self.steps = part.split("\n### ")[1:]
        # What the guide shows, and what stands for it here.
        self.real = {
            "https://sync.example.com": "https://localhost" if self.docker else "http://localhost",
            "sync.example.com": "http://localhost, https://localhost" if self.docker else "localhost",
            f"VERSION={VERSION}": "VERSION=next",
            "EXAMPLE-PASSWORD@database.example.com": f"{PASSWORD}@127.0.0.1",
            "?sslmode=verify-full": "",
            "https://s3.eu-central-1.amazonaws.com": "http://localhost:3900",
            "eu-central-1": "garage",
            "my-bellhop-files": "bellhop",
            "EXAMPLE-KEY": "GK000000000000000000000001",
            "EXAMPLE-SECRET": STORE_SECRET,
        }

    def as_real(self, text):
        for shown in sorted(self.real, key=len, reverse=True):
            text = text.replace(shown, self.real[shown])
        return text

    def instead(self, line):
        """What needs a release, a provider or a real name goes another way."""
        if line.startswith("curl -fLO") and not RELEASED:
            return re.sub("curl .*tar.gz", f"cp {ROOT}/out/$file.tar.gz .", line)
        if line.startswith("curl -I"):
            return line + " --insecure --retry 60 --retry-all-errors --retry-delay 1"
        if "docker compose pull" in line:
            return f"docker tag ghcr.io/mpereira/bellhop-server:{{{VERSION},next}} &&"
        if line.startswith("sudo certbot"):
            return "sleep 2 # nginx stays without HTTPS here, and needs a moment for the reload"
        if line.startswith("pg_"):
            line = line.replace("--host database.example.com ", "").replace("fresh ", "fresh < ")
            return f"{POSTGRES} {line}"
        return re.sub(r"backups/[-0-9]+\.dump", "backups/$(sudo ls backups | tail -n 1)", line)

    def commands(self, block):
        lines = [self.instead(self.as_real(line)) for line in block.splitlines()]
        print("\n".join(f"$ {line}" for line in lines), flush=True)
        state = self.home / "state"
        state.touch()
        # Each block starts where the last one ended, with its variables.
        after = f'echo "cd $PWD; version=${{version:-}}; file=${{file:-}}" > {state}'
        # bash does not stop by itself when a part of `a && b` fails.
        said = run("\n".join([f". {state}", *lines, "test $? = 0", after]), cwd=self.home)
        self.here = Path(re.search("cd (.*?);", state.read_text())[1])
        print(said, flush=True)
        return said

    def settings(self, language, block):
        """Writes each value into its line. Only a secret may get a new one."""
        if language == "toml":
            name, block = block.removeprefix("# ").split("\n", 1)
            file = self.here / name
        else:
            file = self.here / {"ini": ".env", "nginx": "linux/nginx.conf"}[language]
        text = run(["sudo", "cat", file])
        if "[files]" in text and "endpoint" in block:
            text = re.sub(r"^# (\[files\]|\w+ = .*)$", r"\1", text, flags=re.M)
        for line in self.as_real(block).splitlines():
            name = re.match(r"\w+", line)[0]
            line_there = rf"^( *)(?:# )?{name} ?[= ].*$" if language == "nginx" else rf"^()(?:# )?{name} ?=.*$"
            text, count = re.subn(line_there, lambda old: old[1] + line, text, flags=re.M)
            if count == 0 and "secrets" in str(file):
                text, count = f"{text}{line}\n", 1
            assert count == 1, f"{file} has {count} lines with {name}"
        run(["sudo", "tee", file], input=text)

    def step(self, step):
        self.title = step.splitlines()[0]
        print(f"\n### {self.title}", flush=True)
        said = ""
        for language, block in re.findall(r"^```(\w+)\n(.*?)\n```$", step, flags=re.M | re.S):
            if language == "bash":
                said = self.commands(block)
            elif language == "text":
                if block == "EXAMPLE-INVITE":
                    self.real[block] = said.split()[-1]
                assert self.as_real(block) in said, f"the guide shows {block!r}, not {said!r}"
            else:
                self.settings(language, block)

    def folder(self, *arguments):
        return run([DEVICE, *arguments], cwd=self.home)

    def make_two_devices(self):
        for name in ("one", "two"):
            (self.home / name).mkdir()
        invite = self.real["EXAMPLE-INVITE"]
        create([DEVICE, "create", "one", "http://localhost", invite], cwd=self.home)
        pipes = {"stdin": subprocess.PIPE, "stdout": subprocess.PIPE}
        pair = subprocess.Popen([DEVICE, "pair", "one"], cwd=self.home, text=True, **pipes)
        pair.stdin.write("y\n")
        pair.stdin.flush()
        code = next(line.split()[-1] for line in pair.stdout if " join two " in line)
        self.folder("join", "two", code)
        pair.communicate()
        assert pair.returncode == 0

    def sync(self, name, content):
        """A new file goes from one device to the other."""
        # A server that has just started needs a moment.
        run("curl -fsS --retry 60 --retry-all-errors --retry-delay 1 http://localhost/health")
        (self.home / "one" / name).write_bytes(content)
        self.folder("sync", "one")
        self.folder("sync", "two")
        assert (self.home / "two" / name).read_bytes() == content
        print(f"{name} went from one device to the other", flush=True)

    def back_up(self):
        if self.docker:
            again = "sudo rm -r backups/; docker compose up -d --force-recreate backup"
            run(f"{again}; until sudo ls backups | grep dump; do sleep 1; done", cwd=self.here)
        else:
            run(f"{POSTGRES} pg_dump -U bellhop -Fc bellhop > {self.here}/bellhop.dump")
            run(f"{POSTGRES} createdb -U bellhop fresh")

    def start_database(self):
        login = f"--env POSTGRES_USER=bellhop --env POSTGRES_PASSWORD={PASSWORD}"
        here = "--detach --name bellhop-postgres --publish 127.0.0.1:5432:5432"
        run(f"docker run {here} {login} postgres:18-alpine")
        run(f"until {POSTGRES} pg_isready -h 127.0.0.1 -U bellhop; do sleep 1; done")

    def restore_what_is_not_there(self, step):
        """A person's shell goes on after a failure. The database has to survive."""
        block = re.search(r"^```bash\n(.*?)\n```$", step, flags=re.M | re.S)[1]
        block = re.sub(r"backups/[-0-9]+\.dump", "backups/no.dump", block)
        assert subprocess.run(["bash", "-c", block], cwd=self.here, check=False).returncode != 0
        # Not `backup`, or its new file would be the one that comes back.
        run("docker compose up -d server purge", cwd=self.here)
        self.sync("after-a-wrong-name.txt", b"still here")

    def lose_the_computer(self):
        """The settings and the store are left, and the backup or the database."""
        if not self.docker:
            services = "bellhop-server bellhop-purge.timer bellhop-purge"
            run(f"sudo systemctl disable --now {services} && sudo rm -r /var/lib/bellhop")
            return
        self.back_up()
        run("docker compose rm --stop --force web server purge backup migrate database", cwd=self.here)
        run("docker volume rm bellhop-production_database bellhop-production_removals", cwd=self.here)

    def restore_on_a_new_computer(self):
        running = run("docker compose ps --services", cwd=self.here).split()
        assert "server" in running and "purge" not in running, running
        step = next(step for step in self.steps if step.startswith("Restore"))
        self.step(step.replace("server restored", "server restored --removal-log-lost"))

    def go(self):
        if not self.docker:
            run("sudo apt-get update && sudo apt-get install --yes nginx && sudo systemctl start nginx")
            self.start_database()
        for step in self.steps:
            title = step.splitlines()[0]
            if "new computer" in title:
                self.lose_the_computer()
                self.step(step)
                if self.docker:
                    self.restore_on_a_new_computer()
                else:
                    self.step(next(step for step in self.steps if "Start it" in step))
                    self.sync("after-the-move.txt", b"moved")
                continue
            if "Allow images" in title and not self.docker:
                run([ROOT / "scripts/garage.sh", "3900"])
            if "Restore" in title:
                self.back_up()
                self.sync("after-the-backup.txt", b"later")
                if self.docker:
                    self.restore_what_is_not_there(step)
            self.step(step)
            if "Get the files" in title:
                (self.here / "docker-compose.override.yml").write_text(OVERRIDE)
            if "Invite" in title:
                self.make_two_devices()
                self.sync("note.txt", b"hello")
            if "Allow images" in title:
                self.sync("photo.jpg", os.urandom(9_000_000))
            if "Update" in title:
                self.sync("after-the-update.txt", b"new")
            if "Restore" in title:
                self.sync("after-the-restore.txt", b"back")
        if self.docker:
            log = run("docker compose logs 2>&1", cwd=self.here)
            secrets, rights = self.here / "secrets.toml", "2355 400"
        else:
            run("sudo systemctl start bellhop-purge && systemctl is-enabled bellhop-purge.timer")
            log = run("sudo journalctl --unit bellhop-server --unit bellhop-purge")
            secrets, rights = "/etc/bellhop-secrets.toml", "0 640"
        assert re.search(r"deleted \d+ rows and \d+ files", log), "purge did not run"
        assert PASSWORD not in log and STORE_SECRET not in log, "a secret is in the log"
        assert run(["stat", "--format", "%u %a", secrets]).strip() == rights
        print("\nEverything in the guide works.")


os.environ["COMPOSE_PROGRESS"] = "quiet"
Trial(sys.argv[1]).go()
