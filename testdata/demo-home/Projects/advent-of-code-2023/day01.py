import sys

digits = [next(c for c in line if c.isdigit()) + next(c for c in reversed(line) if c.isdigit()) for line in sys.stdin]
print(sum(int(d) for d in digits))
