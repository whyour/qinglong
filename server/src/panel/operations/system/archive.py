"""Private streaming backup helper embedded in the panel executable."""
import os
import pathlib
import resource
import shutil
import sys
import tarfile

Path = pathlib.Path
Pure = pathlib.PurePosixPath
LINK_ROOTS = {"scripts", "repo", "dep_cache", "deps"}
MAX_BYTES = 2 * 1024**3


def bound_memory():
    mib = 1024**2
    limit = 192 * mib
    try:
        pages = int(Path("/proc/self/statm").read_text().split()[0])
        mapped = pages * os.sysconf("SC_PAGE_SIZE")
        limit = max(limit, min(mapped + 128 * mib, 384 * mib))
    except (OSError, ValueError, IndexError):
        pass
    for bound in resource.getrlimit(resource.RLIMIT_AS):
        if bound != resource.RLIM_INFINITY:
            limit = min(limit, bound)
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))


class Members:
    def __init__(self, allowed):
        self.allowed = set(allowed)
        self.remaining = MAX_BYTES
        self.seen = {}
        self.links = {}

    def check(self, item):
        name = Pure(item.name)
        parts = name.parts
        if (not parts or parts[0] != "data" or ".." in parts or "\\" in item.name
                or (len(parts) > 1 and parts[1] not in self.allowed)
                or len(parts) > 64 or len(item.name) > 1024
                or len(self.seen) >= 50000 or name in self.seen
                or item.size < 0 or item.issparse()):
            raise ValueError("invalid member")
        self.remaining -= item.size
        if self.remaining < 0 or (len(parts) <= 2 and not item.isdir()):
            raise ValueError("invalid size or root")
        if item.isdir():
            self.seen[name] = None
        elif item.isfile():
            self.seen[name] = item.size
        elif (item.issym() or item.islnk()) and parts[1] in LINK_ROOTS:
            link = item.linkname
            if not link or len(link) > 1024 or "\\" in link or Pure(link).is_absolute():
                raise ValueError("invalid link")
            self.seen[name] = -1
            self.links[name] = (link, item.islnk())
        else:
            raise ValueError("unsupported member")
        return item

    def validate(self):
        # No extraction through links, regardless of archive order. A link
        # target must name an actual member in the same selected directory.
        for name in self.seen:
            if any(parent in self.links for parent in name.parents):
                raise ValueError("link as directory")
        # Include directory containment as well as directory links. Two
        # sibling folders can otherwise link to one another without either
        # link targeting an ancestor or another link directly.
        edges = {}
        for name, size in self.seen.items():
            if size is None:
                edges.setdefault(name.parent, []).append(name)
        for name, (link, hard) in self.links.items():
            if hard:
                target = Pure(link)
                if (".." in target.parts or target.parts[:2] != name.parts[:2]
                        or (self.seen.get(target) or 0) < 0 or self.seen.get(target) is None):
                    raise ValueError("invalid hard link")
                self.remaining -= self.seen[target]
                if self.remaining < 0:
                    raise ValueError("link copies too large")
                continue
            target = name.parent
            parts = Pure(link).parts
            for index, part in enumerate(parts):
                if part == "..":
                    if len(target.parts) <= 2:
                        raise ValueError("link outside selected folder")
                    target = target.parent
                else:
                    target = target / part
                    # A validated hard link is a regular file. Tar may
                    # choose either name as the first inode it encounters.
                    if target not in self.seen or (
                        target in self.links and not self.links[target][1]
                    ) or (index + 1 < len(parts) and self.seen[target] is not None):
                        raise ValueError("missing member or link chain")
            if target not in self.seen or target in name.parents or target == name:
                raise ValueError("dangling or cyclic link")
            if self.seen[target] is None:
                edges.setdefault(name.parent, []).append(target)
        # Iterative cycle detection also bounds stack usage on long chains.
        incoming = {}
        for parent, children in edges.items():
            incoming.setdefault(parent, 0)
            for child in children:
                incoming[child] = incoming.get(child, 0) + 1
        ready = [node for node, degree in incoming.items() if not degree]
        while ready:
            node = ready.pop()
            del incoming[node]
            for child in edges.get(node, ()):
                incoming[child] -= 1
                if not incoming[child]:
                    ready.append(child)
        if incoming:
            raise ValueError("directory link cycle")


def pack(output, source, folders):
    members = Members(folders)
    with tarfile.open(output, "x:gz", dereference=False) as tar:
        for folder in folders:
            src = (output.parent if folder == "db" else source) / folder
            tar.add(src, arcname="data/" + folder, filter=members.check)
        members.validate()
    if output.stat().st_size >= 1024**3:
        raise ValueError("archive exceeds upload limit")


def unpack(root, folders):
    bound_memory()
    members = Members(folders)
    with tarfile.open(root / "data.tgz", "r|gz") as tar:
        for item in tar:
            members.check(item)
            path = Pure(item.name)
            dest = root / path
            if item.isdir():
                dest.mkdir(parents=True, exist_ok=True, mode=0o700)
            elif item.isfile():
                dest.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(item) as src, dest.open("xb") as dst:
                    shutil.copyfileobj(src, dst)
                os.chmod(dest, item.mode & 0o777)
            print(str(path) + ("/" if item.isdir() else ""))
    if not members.seen:
        raise ValueError("empty archive")
    members.validate()
    for name, (link, hard) in members.links.items():
        dest = root / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        if hard:
            os.link(root / link, dest, follow_symlinks=False)
        else:
            dest.symlink_to(link)


if __name__ == "__main__":
    if sys.argv[1] == "pack":
        pack(Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4:])
    elif sys.argv[1] == "unpack":
        unpack(Path(sys.argv[2]), sys.argv[3:])
    else:
        raise ValueError("unknown backup operation")
