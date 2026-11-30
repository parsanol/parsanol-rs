# Benchmark receipts

- commit: `ea84a7ab2d769d6e5318f57fddfe04306b8dec63`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000089219`
- date: 2026-11-30
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 1678 |
| json/parsanol/small | 1927 |
| json/parsanol-parslet/small | 2079 |
| expression/parsanol/tiny | 501 |
| expression/parsanol/medium | 742 |
| expression/parsanol/large | 831 |
| express/parsanol/tiny | 854 |
| express/parsanol/small | 1012 |
| throughput/parsanol_json | 1936 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 1133 |
| json/B_direct_null | 1105 |
| json/A_serialize_42 | 1468 |
| json/B_direct_42 | 1318 |
| calculator/A_serialize_simple | 3453 |
| calculator/B_direct_simple | 3456 |
| calculator/A_serialize_add | 4810 |
| calculator/B_direct_add | 4742 |
| calculator/A_serialize_complex | 5565 |
| calculator/B_direct_complex | 5506 |
| csv/A_serialize_small | 854 |
| csv/B_direct_small | 791 |
| csv/A_serialize_large | 1278 |
| csv/B_direct_large | 1144 |
| summary/A_total_serialize | 14213 |
| summary/B_total_direct | 13807 |
