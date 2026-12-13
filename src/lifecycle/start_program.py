"""Exec a terminal program with its transient environment and startup title."""
import json
import os
import shlex
import sys

NAMED_PROGRAMS = {"agy", "htop", "nvtop", "transcription-server"}


def transcription_variable(name):
    return name.startswith("WHISPER_") or name in {
        "ASSISTANT_DESKTOP_QUEUE_WORKER", "CUDA_VISIBLE_DEVICES", "HF_HOME",
        "TORCH_HOME", "TRANSCRIPTION_SERVER_REVISION", "UV_CACHE_DIR",
        "UV_PROJECT_ENVIRONMENT", "XDG_CACHE_HOME", "XDG_STATE_HOME",
    }


def safe_title(title):
    return (isinstance(title, str)
            and not any(ord(char) < 32 or 127 <= ord(char) < 160 or 0xD800 <= ord(char) <= 0xDFFF
                        for char in title)
            and len(title.encode()) <= 16384)


def title_hint(kind, hint):
    if kind in NAMED_PROGRAMS or not safe_title(hint):
        return ""
    plain = hint.replace("\u0336", "").strip().lstrip("- ").casefold()
    return hint if plain and plain != "terminal" else ""


def startup_title(kind, hint, cwd, home):
    if kind in NAMED_PROGRAMS:
        if home and os.path.commonpath((cwd, home)) == home:
            relative = os.path.relpath(cwd, home)
            cwd = "~" if relative == "." else f"~/{relative}"
        title = f"{kind} {cwd}"
        return title if safe_title(title) else kind
    return title_hint(kind, hint)


def fish_argv(source, shell, kind, executable, arguments, environment_file="", title="", after=None):
    # Escape backslashes outside single quotes, where Fish and POSIX agree.
    command = " ".join(r"\\".join(map(shlex.quote, part.split("\\"))) for part in (
        "/usr/bin/python3", "-I", "-c", source, environment_file, kind, title, executable, *arguments
    ))
    if after:
        command += "; " + after
    return [shell, *(["--login"] if kind == "pi" else []), "--interactive", "--init-command", command]


def main():
    if sys.argv[1:2] == ["--fish"]:
        source, shell, kind, executable, *options = sys.argv[2:]
        os.execvp(shell, fish_argv(source, shell, kind, executable, [executable, *options]))
    environment_file, kind, hint, executable = sys.argv[1:5]
    env = os.environ.copy()
    if kind == "transcription-server":
        env = {key: value for key, value in env.items() if not transcription_variable(key)}
    if environment_file:
        with open(environment_file, "rb") as stream:
            data = stream.read(16385)
        if len(data) > 16384:
            raise ValueError("Restart environment exceeds its limit")
        for key, value in json.loads(data).items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value
    home = env.get("HOME")
    title = startup_title(kind, hint, os.getcwd(), os.path.abspath(home) if home else None)
    if title:
        os.write(1, b"\033]2;" + title.encode() + b"\007")
    os.execvpe(executable, sys.argv[5:], env)


if __name__ == "__main__":
    main()
