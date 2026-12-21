# Benchmark receipts

- commit: `f74f5a66c235bbe7407247a9041ae693d724348f`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000113402`
- date: 2026-12-21
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 2286 |
| json/parsanol/small | 2665 |
| json/parsanol-parslet/small | 2558 |
| expression/parsanol/tiny | 600 |
| expression/parsanol/medium | 703 |
| expression/parsanol/large | 788 |
| express/parsanol/tiny | 1401 |
| express/parsanol/small | 1659 |
| throughput/parsanol_json | 2572 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 848 |
| json/B_direct_null | 834 |
| json/A_serialize_42 | 994 |
| json/B_direct_42 | 949 |
| calculator/A_serialize_simple | 2459 |
| calculator/B_direct_simple | 2396 |
| calculator/A_serialize_add | 3176 |
| calculator/B_direct_add | 3168 |
| calculator/A_serialize_complex | 3687 |
| calculator/B_direct_complex | 3574 |
| csv/A_serialize_small | 808 |
| csv/B_direct_small | 768 |
| csv/A_serialize_large | 1220 |
| csv/B_direct_large | 1033 |
| summary/A_total_serialize | 9882 |
| summary/B_total_direct | 9215 |
