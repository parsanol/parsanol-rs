# Benchmark receipts

- commit: `f67a1295d3b0270e219c3376396b632cc2208f65`
- rustc: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- machine: `GitHub Actions 1000103381`
- date: 2026-12-15
- method: criterion, bounded CI run (sample-size 10, 1s warm-up, 3s measure); the reported number is the criterion estimate in ns/iter

## libraries — parsanol native vs the parslet-compatibility path

The campaign bar ("beat parslet on both paths") measured on the
same wire: the native engine and the parslet-compatibility
transformation over identical grammars and inputs.

| benchmark | ns/iter |
|---|---:|
| json/parsanol/tiny | 2588 |
| json/parsanol/small | 3039 |
| json/parsanol-parslet/small | 2994 |
| expression/parsanol/tiny | 709 |
| expression/parsanol/medium | 828 |
| expression/parsanol/large | 895 |
| express/parsanol/tiny | 1583 |
| express/parsanol/small | 1813 |
| throughput/parsanol_json | 2980 |

## comparison — summary groups (serialize vs direct paths)

| benchmark | ns/iter |
|---|---:|
| json/A_serialize_null | 932 |
| json/B_direct_null | 1004 |
| json/A_serialize_42 | 1112 |
| json/B_direct_42 | 1050 |
| calculator/A_serialize_simple | 2787 |
| calculator/B_direct_simple | 2776 |
| calculator/A_serialize_add | 3616 |
| calculator/B_direct_add | 3619 |
| calculator/A_serialize_complex | 4094 |
| calculator/B_direct_complex | 4145 |
| csv/A_serialize_small | 908 |
| csv/B_direct_small | 865 |
| csv/A_serialize_large | 1281 |
| csv/B_direct_large | 1159 |
| summary/A_total_serialize | 11340 |
| summary/B_total_direct | 11105 |
