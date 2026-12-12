"""Offline integration tests. Requires Python 3, Cargo and prepared Windows tools."""
import functools
import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import threading


def main():
    project = Path(__file__).resolve().parent
    ffmpeg = project / "bundle" / "tools" / "ffmpeg.exe"
    with tempfile.TemporaryDirectory() as folder:
        for ext, video, audio in [("mp4", "libx264", "aac"), ("webm", "libvpx-vp9", "libopus")]:
            subprocess.run([
                ffmpeg, "-loglevel", "error", "-f", "lavfi", "-i", "color=c=blue:s=320x240:r=10",
                "-f", "lavfi", "-i", "anullsrc", "-t", "1", "-c:v", video,
                "-c:a", audio, Path(folder) / f"test.{ext}",
            ], check=True)
        for output, streams in [("video.mp4", ["-an"]), ("audio.m4a", ["-vn"]),
                                ("large.mp4", ["-an", "-vf", "scale=960:720", "-c:v", "libx264"])]:
            subprocess.run([
                ffmpeg, "-loglevel", "error", "-i", Path(folder) / "test.mp4", *streams,
                Path(folder) / output,
            ], check=True)
        subprocess.run([
            ffmpeg, "-loglevel", "error", "-f", "lavfi", "-i", "color=blue:s=320x240",
            "-frames:v", "1", "-update", "1", Path(folder) / "cover.jpg",
        ], check=True)
        (Path(folder) / "broken.jpg").write_bytes(b"not a jpeg")
        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=folder)
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                env = dict(os.environ, NO_PROXY="127.0.0.1,localhost,::1", LOCAL_MEDIA_TEST_URL=f"http://127.0.0.1:{server.server_port}")
                return subprocess.run([
                    "cargo", "test", "--release", "--locked", "--offline", "--",
                    "--test-threads=1", "--include-ignored", "--skip", "downloads_audio_and_video_to_separate_folders",
                ], cwd=project, env=env).returncode
            finally:
                server.shutdown()


if __name__ == "__main__":
    raise SystemExit(main())
