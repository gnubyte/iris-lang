def main():
    xs = [(i * 7919) % 100003 for i in range(300000)]
    ys = sorted(xs)
    zs = sorted(xs, key=lambda v: -v)
    total = 0
    for i in range(0, len(ys), 1000):
        total += ys[i] - zs[i]
    print(total, ys[0], zs[0])

main()
