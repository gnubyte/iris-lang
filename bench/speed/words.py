def main():
    words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"]
    counts: dict[str, int] = {}
    parts: list[str] = []
    for i in range(400000):
        w = words[i % 8] + str(i % 100)
        counts[w] = counts.get(w, 0) + 1
        if i % 1000 == 0:
            parts.append(w.upper())
    text = ",".join(parts)
    print(len(counts), len(text), counts["alpha0"])

main()
