"""Measure the pre-event taskbar request loop and Start provider waits on Windows."""

import argparse
import json
import os
from pathlib import Path
from queue import Empty, Queue
import statistics
import subprocess
import tempfile
from threading import Thread
import time


class Host:
    def __init__(self, executable, environment=None):
        self.process = subprocess.Popen(
            [executable], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, encoding="utf-8", env=environment,
        )
        self.responses = Queue()
        Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.responses.put(line)
        self.responses.put(None)

    def request(self, message, timeout=5):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()
        response = self.responses.get(timeout=timeout)
        if response is None:
            raise RuntimeError(f"Host exited with code {self.process.wait()}")
        return json.loads(response)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdout.close()


def measure_taskbar(binary_directory, duration):
    with Host(binary_directory / "taskbar-state-host.exe") as taskbar, Host(
        binary_directory / "system-status-host.exe"
    ) as status:
        start = time.perf_counter()
        tick = 0
        requests = 0
        snapshots = set()
        while time.perf_counter() - start < duration:
            tick = (tick + 1) % 256
            if tick % 10 == 0:
                status.request("snapshot", timeout=0.25)
            if tick % 2 == 0:
                response = taskbar.request("snapshot", timeout=0.1)
                if response["kind"] != "snapshot":
                    raise RuntimeError("Taskbar host rejected snapshot")
                snapshots.add(json.dumps(response["value"], sort_keys=True))
                requests += 1
            time.sleep(0.05)
        elapsed = time.perf_counter() - start
    return {
        "elapsed_seconds": round(elapsed, 2),
        "snapshot_requests": requests,
        "requests_per_second": round(requests / elapsed, 2),
        "distinct_snapshots": len(snapshots),
    }


def measure_subscribed_taskbar(binary_directory, duration):
    with Host(binary_directory / "taskbar-state-host.exe") as taskbar:
        initial = taskbar.request("subscribe")
        if initial["kind"] != "snapshot":
            raise RuntimeError("Taskbar host rejected subscription")
        try:
            unexpected = taskbar.responses.get(timeout=duration)
        except Empty:
            pass
        else:
            raise RuntimeError(f"Unexpected idle update or host exit: {unexpected!r}")
        if taskbar.request("shutdown")["kind"] != "shutdown":
            raise RuntimeError("Taskbar host did not acknowledge shutdown")
    return {"idle_seconds": duration, "subscription_requests": 1, "idle_updates": 0}


def measure_search(binary_directory, samples):
    with tempfile.TemporaryDirectory(prefix="superdesktop-search-") as directory:
        root = Path(directory)
        documents = root / "Documents"
        documents.mkdir()
        for folder in range(90):
            subfolder = documents / f"folder-{folder}"
            subfolder.mkdir()
            for entry in range(100):
                (subfolder / f"document-{entry}.txt").touch()
        (documents / "display-fixture.txt").touch()
        programs = root / "Microsoft" / "Windows" / "Start Menu" / "Programs"
        programs.mkdir(parents=True)
        (programs / "display-fixture.lnk").touch()
        env = dict(os.environ, USERPROFILE=directory, ProgramData=directory, APPDATA=directory)
        with Host(binary_directory / "shell-provider-host.exe", env) as host:
            medians = {}
            for providers in (["applications", "settings", "files"], ["applications", "settings"]):
                elapsed = []
                for sample in range(samples):
                    request_id = str(sample)
                    request = {
                        "protocol": {"major": 1, "minor": 1},
                        "request_id": request_id,
                        "correlation_id": request_id,
                        "deadline_unix_ms": int(time.time() * 1000) + 2000,
                        "payload": {
                            "kind": "search", "generation": sample, "text": "display",
                            "max_results": 100, "providers": providers,
                        },
                    }
                    start = time.perf_counter()
                    response = host.request(request, timeout=2)
                    elapsed.append((time.perf_counter() - start) * 1000)
                    if response["terminal"] != "success":
                        raise RuntimeError(response)
                    batches = response["body"]["value"]
                    if [batch["provider"] for batch in batches] != providers:
                        raise RuntimeError("Search host did not return every requested provider")
                    if not all(batch["results"] for batch in batches):
                        raise RuntimeError("Search fixture did not match every requested provider")
                medians["+".join(providers)] = {
                    "median_ms": round(statistics.median(elapsed), 2),
                    "max_ms": round(max(elapsed), 2),
                }
        return {"fixture_files": 9001, "samples_per_configuration": samples, "wait": medians}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_directory", type=Path, help="Directory with matching Windows hosts")
    parser.add_argument("--duration", default=5.0, type=float)
    parser.add_argument("--samples", default=7, type=int)
    parser.add_argument("--subscribed-taskbar", action="store_true")
    args = parser.parse_args()
    if args.duration <= 0 or args.samples <= 0:
        parser.error("duration and samples must be positive")
    directory = args.binary_directory.resolve(strict=True)
    measure = measure_subscribed_taskbar if args.subscribed_taskbar else measure_taskbar
    print(json.dumps({
        "taskbar_state_provider": measure(directory, args.duration),
        "start_search_provider": measure_search(directory, args.samples),
    }, indent=2))


if __name__ == "__main__":
    main()
