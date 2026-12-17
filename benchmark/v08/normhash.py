"""SHA-256 of a Nivora COPC with the LAS generating-software field zeroed."""
import hashlib, sys
for path in sys.argv[1:]:
    with open(path, 'rb') as f:
        head = f.read(90)
        if not head[58:].startswith(b'Nivora Engine '):
            raise SystemExit(f'{path}: unexpected LAS producer')
        print(hashlib.file_digest(f, lambda: hashlib.sha256(head[:58] + bytes(32))).hexdigest(), path)
