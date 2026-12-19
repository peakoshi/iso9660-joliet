# Changelog

## 0.1.1 - 2026-12-19

Directory walks now include valid Joliet names that exceed 255 bytes when converted to UTF-8. The name limit is counted in UTF-16 units. When extracting a file, check the destination filesystem’s byte limit separately.

## 0.1.0

First release.
