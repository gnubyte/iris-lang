def count_primes(n: int) -> int:
    sieve = [True] * (n + 1)
    sieve[0] = False
    sieve[1] = False
    i = 2
    while i * i <= n:
        if sieve[i]:
            j = i * i
            while j <= n:
                sieve[j] = False
                j += i
        i += 1
    count = 0
    for flag in sieve:
        if flag:
            count += 1
    return count

def main():
    print(count_primes(5000000))

main()
