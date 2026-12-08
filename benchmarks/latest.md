# Benchmark receipts

- commit: `77a4374efab1c1e4773849c9c327b84eb0910837`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000098001`
- date: 2026-12-08
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 3606 |
| json/parsanol/small | 4005 |
| json/parsanol-parslet/small | 3928 |
| expression/parsanol/tiny | 839 |
| expression/parsanol/medium | 1028 |
| expression/parsanol/large | 1136 |
| express/parsanol/tiny | 1838 |
| express/parsanol/small | 2236 |
| throughput/parsanol_json | 3946 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 1276 |
| json/B_direct_null | 1274 |
| json/A_serialize_42 | 1398 |
| json/B_direct_42 | 1360 |
| calculator/A_serialize_simple | 3751 |
| calculator/B_direct_simple | 3692 |
| calculator/A_serialize_add | 4888 |
| calculator/B_direct_add | 4931 |
| calculator/A_serialize_complex | 5683 |
| calculator/B_direct_complex | 5550 |
| csv/A_serialize_small | 1201 |
| csv/B_direct_small | 1109 |
| csv/A_serialize_large | 1787 |
| csv/B_direct_large | 1627 |
| summary/A_total_serialize | 15355 |
| summary/B_total_direct | 15019 |
