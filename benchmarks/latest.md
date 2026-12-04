# Benchmark receipts

- commit: `105c0f3b6738c3b5827bdb3b5580a702409d7fc0`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000093575`
- date: 2026-12-04
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 2182 |
| json/parsanol/small | 2521 |
| json/parsanol-parslet/small | 2409 |
| expression/parsanol/tiny | 568 |
| expression/parsanol/medium | 710 |
| expression/parsanol/large | 757 |
| express/parsanol/tiny | 1380 |
| express/parsanol/small | 1584 |
| throughput/parsanol_json | 2482 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 813 |
| json/B_direct_null | 849 |
| json/A_serialize_42 | 945 |
| json/B_direct_42 | 922 |
| calculator/A_serialize_simple | 2362 |
| calculator/B_direct_simple | 2378 |
| calculator/A_serialize_add | 3068 |
| calculator/B_direct_add | 3041 |
| calculator/A_serialize_complex | 3606 |
| calculator/B_direct_complex | 3583 |
| csv/A_serialize_small | 829 |
| csv/B_direct_small | 780 |
| csv/A_serialize_large | 1192 |
| csv/B_direct_large | 1066 |
| summary/A_total_serialize | 9739 |
| summary/B_total_direct | 9682 |
