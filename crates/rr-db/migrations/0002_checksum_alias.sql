-- Maps upstream checksums (e.g. SHA-1 in old repositories) to pool blobs, so
-- packages already in the pool are not downloaded again.
CREATE TABLE checksum_alias (
    algo    TEXT NOT NULL,
    value   TEXT NOT NULL,
    sha256  TEXT NOT NULL,
    PRIMARY KEY (algo, value)
) WITHOUT ROWID;
