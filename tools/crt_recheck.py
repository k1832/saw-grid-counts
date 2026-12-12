"""Independent re-check of a CRT reconstruction, written separately from the engine's rnscheck.

Reads a residue file (lines "prime residue tag", '#' comments) and a value file, then checks that
the value matches every residue, that it lies below the product of all moduli but the two largest,
and that every reconstruction leaving out two moduli gives the same value.
Usage: crt_recheck.py RESIDUES VALUE_FILE"""
import math
import sys
from itertools import combinations


def crt(lanes):
    x, m = 0, 1
    for p, r in lanes:
        x += m * ((r - x) * pow(m, -1, p) % p)
        m *= p
    return x


def main(residue_path, value_path):
    lanes = []
    for line in open(residue_path):
        if line.strip() and not line.startswith('#'):
            p, r = line.split()[:2]
            lanes.append((int(p), int(r)))
    value = int(open(value_path).read().strip())
    primes = [p for p, _ in lanes]
    assert len(set(primes)) == len(primes), 'repeated modulus'
    k = len(lanes)
    reduced = math.prod(sorted(primes)[:k - 2])
    print(f'moduli {k}, value {len(str(value))} digits / {value.bit_length()} bits, '
          f'range of the {k - 2} smallest {reduced.bit_length()} bits, '
          f'margin {math.log2(reduced / value):.2f} bits')
    print('value matches every residue:', all(value % p == r for p, r in lanes))
    print('full reconstruction equals value:', crt(lanes) == value)
    agree = sum(crt([l for i, l in enumerate(lanes) if i not in drop]) == value
                for drop in combinations(range(k), 2))
    print(f'leave-two-out reconstructions equal to value: {agree} of {k * (k - 1) // 2}')


if __name__ == '__main__':
    main(*sys.argv[1:3])
