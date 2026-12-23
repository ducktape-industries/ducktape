/* Answers a program's fsync and fdatasync at once. .forge/workflows/gates.toml#tests preloads it into
   the test programs alone: their files are deleted with the run, so nothing reads what a disk confirms. */
int fsync(int file) { return 0; }
int fdatasync(int file) { return 0; }
