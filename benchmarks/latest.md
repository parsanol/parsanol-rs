# Benchmark receipts

- commit: `7c2f5abcad0fa678b989e384b584d50ec6330ad4`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000097483`
- date: 2026-12-07
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 3523 |
| json/parsanol/small | 4010 |
| json/parsanol-parslet/small | 3866 |
| expression/parsanol/tiny | 786 |
| expression/parsanol/medium | 1017 |
| expression/parsanol/large | 1145 |
| express/parsanol/tiny | 1870 |
| express/parsanol/small | 2218 |
| throughput/parsanol_json | 3869 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 1292 |
| json/B_direct_null | 1229 |
| json/A_serialize_42 | 1487 |
| json/B_direct_42 | 1398 |
| calculator/A_serialize_simple | 3747 |
| calculator/B_direct_simple | 3919 |
| calculator/A_serialize_add | 5151 |
| calculator/B_direct_add | 5001 |
| calculator/A_serialize_complex | 5709 |
| calculator/B_direct_complex | 5773 |
| csv/A_serialize_small | 1255 |
| csv/B_direct_small | 1137 |
| csv/A_serialize_large | 1787 |
| csv/B_direct_large | 1622 |
| summary/A_total_serialize | 15307 |
| summary/B_total_direct | 14965 |
