def main():
    total = 0
    i = 0
    while i < 10000000:
        if i % 3 == 0:
            total += i
        else:
            total -= 1
        i += 1
    print(total)

main()
