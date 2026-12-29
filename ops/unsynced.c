/* Answers a program's fsync and fdatasync at once. beside.py loads it into the test programs alone:
   their files are deleted with the run, so nothing reads what a disk confirms. */
int fsync(int file) { return 0; }
int fdatasync(int file) { return 0; }
