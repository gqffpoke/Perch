# 第4次: 起動の区間別実測

[測定方法・要約・限界](runtime-probes.md#第4次-先頭を描ける時点と全件確定を分離)への補足。16工程を分離し、工程内訳も含めた集計。各表は初出のイベントを使い、包含する値を合計しない。配布元バイナリのSHA-256は Windows MSVC `0b28629d2ef68de615062a09b4bdec967c75cb5c2f2a969d0293db51c18fe64a`、Linux GNU `9b9684038b4df6355e58ec1f99534991219e9848263aae41844928c98c084800`。冷間5回は範囲・中央値のみ、ウォーム20回はnearest-rank p95も記載した。

## Windows 11 x86_64 MSVC / ConPTY

### database_cache_cold, 300,000 articles, n=5
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 123.078 / 124.514 / 125.833 | — |
| PTY setup + launch → confirmed count frame | 994.950 / 996.250 / 996.800 | — |
| spawn → Rust entry (wall clock) | 16.553 / 17.208 / 19.023 | — |
| CLI + profile path | 0.492 / 0.499 / 0.531 | — |
| configuration load/validate | 0.315 / 0.359 / 0.441 | — |
| profile lock | 0.175 / 0.184 / 0.194 | — |
| SQLite handle + post-check setup | 1.306 / 1.364 / 1.472 | — |
| schema check | 1.117 / 1.276 / 1.465 | — |
| retention policy | 1.024 / 1.097 / 1.432 | — |
| schedule reconcile | 0.802 / 1.026 / 1.226 | — |
| initial sidebar | 30.353 / 31.331 / 33.397 | — |
| app query + SQL prepare | 1.827 / 1.884 / 2.239 | — |
| SQL → first matching row | 1.957 / 2.404 / 2.639 | — |
| SQL → complete prefix (inclusive) | 38.599 / 39.094 / 39.385 | — |
| membership scan (inclusive) | 910.386 / 916.761 / 921.273 | — |
| scratch writes (inside full scan) | 15.006 / 15.547 / 15.787 | — |
| prefix metadata hydration (inside prefix) | 26.580 / 26.925 / 27.748 | — |
| app row projection | 0.019 / 0.024 / 0.028 | — |
| first draw → flush return | 0.989 / 1.027 / 1.182 | — |
| Rust entry → observed frame (wall clock) | 98.496 / 99.981 / 101.647 | — |
| flush return → observed frame (signed wall bridge) | -0.245 / -0.160 / -0.149 | — |
| migration (when required) | not recorded | — |

### database_cache_cold, 1,000,000 articles, n=5
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 187.055 / 190.796 / 202.370 | — |
| PTY setup + launch → confirmed count frame | 3155.395 / 3160.648 / 3177.115 | — |
| spawn → Rust entry (wall clock) | 16.571 / 17.242 / 18.940 | — |
| CLI + profile path | 0.482 / 0.496 / 0.562 | — |
| configuration load/validate | 0.304 / 0.337 / 0.348 | — |
| profile lock | 0.184 / 0.195 / 0.222 | — |
| SQLite handle + post-check setup | 1.341 / 1.446 / 1.486 | — |
| schema check | 1.147 / 1.186 / 1.348 | — |
| retention policy | 2.445 / 2.534 / 3.065 | — |
| schedule reconcile | 2.745 / 3.148 / 4.162 | — |
| initial sidebar | 91.293 / 91.790 / 94.644 | — |
| app query + SQL prepare | 1.934 / 1.961 / 2.674 | — |
| SQL → first matching row | 2.158 / 2.204 / 2.928 | — |
| SQL → complete prefix (inclusive) | 39.297 / 40.663 / 41.037 | — |
| membership scan (inclusive) | 3061.795 / 3084.309 / 3087.149 | — |
| scratch writes (inside full scan) | 63.154 / 64.165 / 64.699 | — |
| prefix metadata hydration (inside prefix) | 27.573 / 28.711 / 29.115 | — |
| app row projection | 0.018 / 0.018 / 0.028 | — |
| first draw → flush return | 0.928 / 0.979 / 1.171 | — |
| Rust entry → observed frame (wall clock) | 162.931 / 167.912 / 176.930 | — |
| flush return → observed frame (signed wall bridge) | -0.232 / -0.199 / -0.190 | — |
| migration (when required) | not recorded | — |

### database_cache_warm, 300,000 articles, n=20
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 45.692 / 47.828 / 78.375 | 62.833 |
| PTY setup + launch → confirmed count frame | 198.247 / 202.527 / 219.909 | 204.567 |
| spawn → Rust entry (wall clock) | 15.591 / 16.724 / 36.766 | 19.060 |
| CLI + profile path | 0.316 / 0.428 / 0.543 | 0.525 |
| configuration load/validate | 0.172 / 0.263 / 0.298 | 0.294 |
| profile lock | 0.136 / 0.161 / 0.225 | 0.208 |
| SQLite handle + post-check setup | 0.129 / 0.183 / 0.310 | 0.200 |
| schema check | 0.636 / 0.760 / 0.842 | 0.827 |
| retention policy | 0.105 / 0.118 / 0.158 | 0.137 |
| schedule reconcile | 0.337 / 0.370 / 0.469 | 0.456 |
| initial sidebar | 3.603 / 4.092 / 5.032 | 4.583 |
| app query + SQL prepare | 0.401 / 0.494 / 0.582 | 0.567 |
| SQL → first matching row | 0.428 / 0.537 / 0.623 | 0.615 |
| SQL → complete prefix (inclusive) | 2.005 / 2.656 / 3.789 | 3.068 |
| membership scan (inclusive) | 128.222 / 135.816 / 145.489 | 145.379 |
| scratch writes (inside full scan) | 14.803 / 15.880 / 19.288 | 18.568 |
| prefix metadata hydration (inside prefix) | 1.177 / 1.445 / 1.862 | 1.640 |
| app row projection | 0.017 / 0.024 / 0.027 | 0.027 |
| first draw → flush return | 0.591 / 0.679 / 0.956 | 0.734 |
| Rust entry → observed frame (wall clock) | 22.766 / 25.448 / 37.416 | 37.209 |
| flush return → observed frame (signed wall bridge) | -0.207 / -0.153 / 15.428 | 15.264 |
| migration (when required) | not recorded | — |

### database_cache_warm, 1,000,000 articles, n=20
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 47.616 / 49.106 / 64.479 | 64.216 |
| PTY setup + launch → confirmed count frame | 515.300 / 592.583 / 597.291 | 596.059 |
| spawn → Rust entry (wall clock) | 15.712 / 16.509 / 17.983 | 17.973 |
| CLI + profile path | 0.310 / 0.438 / 0.535 | 0.501 |
| configuration load/validate | 0.169 / 0.259 / 0.334 | 0.330 |
| profile lock | 0.112 / 0.156 / 0.205 | 0.202 |
| SQLite handle + post-check setup | 0.126 / 0.179 / 0.240 | 0.219 |
| schema check | 0.619 / 0.722 / 0.896 | 0.850 |
| retention policy | 0.232 / 0.267 / 0.317 | 0.312 |
| schedule reconcile | 0.890 / 0.946 / 1.024 | 1.004 |
| initial sidebar | 9.705 / 10.302 / 10.652 | 10.609 |
| app query + SQL prepare | 0.368 / 0.495 / 0.576 | 0.568 |
| SQL → first matching row | 0.462 / 0.653 / 0.773 | 0.737 |
| SQL → complete prefix (inclusive) | 2.028 / 2.645 / 2.829 | 2.783 |
| membership scan (inclusive) | 458.790 / 466.867 / 490.231 | 482.732 |
| scratch writes (inside full scan) | 61.444 / 62.804 / 64.366 | 64.125 |
| prefix metadata hydration (inside prefix) | 0.996 / 1.404 / 1.490 | 1.479 |
| app row projection | 0.015 / 0.024 / 0.032 | 0.026 |
| first draw → flush return | 0.592 / 0.678 / 1.026 | 0.882 |
| Rust entry → observed frame (wall clock) | 24.130 / 27.034 / 41.112 | 41.000 |
| flush return → observed frame (signed wall bridge) | -0.551 / -0.182 / 14.219 | -0.140 |
| migration (when required) | not recorded | — |

## Linux x86_64 GNU / WSL2 Unix PTY

### database_cache_cold, 300,000 articles, n=5
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 68.120 / 68.511 / 89.395 | — |
| PTY setup + launch → confirmed count frame | 991.791 / 992.022 / 1397.126 | — |
| spawn → Rust entry (wall clock) | 2.516 / 2.621 / 4.206 | — |
| CLI + profile path | 0.273 / 0.303 / 0.351 | — |
| configuration load/validate | 0.110 / 0.115 / 0.119 | — |
| profile lock | 0.037 / 0.039 / 0.054 | — |
| SQLite handle + post-check setup | 0.281 / 0.298 / 16.308 | — |
| schema check | 0.816 / 0.917 / 1.019 | — |
| retention policy | 1.248 / 1.612 / 1.695 | — |
| schedule reconcile | 0.339 / 0.352 / 0.649 | — |
| initial sidebar | 21.896 / 22.804 / 23.857 | — |
| app query + SQL prepare | 0.937 / 0.974 / 1.077 | — |
| SQL → first matching row | 1.312 / 1.361 / 1.520 | — |
| SQL → complete prefix (inclusive) | 24.073 / 27.518 / 28.947 | — |
| membership scan (inclusive) | 943.075 / 951.026 / 1332.045 | — |
| scratch writes (inside full scan) | 18.624 / 19.313 / 20.189 | — |
| prefix metadata hydration (inside prefix) | 17.156 / 18.786 / 19.819 | — |
| app row projection | 0.009 / 0.009 / 0.012 | — |
| first draw → flush return | 0.282 / 0.307 / 0.346 | — |
| Rust entry → observed frame (wall clock) | 65.521 / 65.794 / 84.964 | — |
| flush return → observed frame (signed wall bridge) | -0.043 / 0.035 / 0.058 | — |
| migration (when required) | not recorded | — |

### database_cache_cold, 1,000,000 articles, n=5
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 113.682 / 121.863 / 144.180 | — |
| PTY setup + launch → confirmed count frame | 2909.920 / 3050.675 / 4434.778 | — |
| spawn → Rust entry (wall clock) | 2.622 / 2.665 / 3.091 | — |
| CLI + profile path | 0.258 / 0.294 / 0.317 | — |
| configuration load/validate | 0.106 / 0.121 / 0.205 | — |
| profile lock | 0.038 / 0.049 / 0.086 | — |
| SQLite handle + post-check setup | 0.323 / 0.338 / 0.391 | — |
| schema check | 0.895 / 0.913 / 1.005 | — |
| retention policy | 3.812 / 5.377 / 7.823 | — |
| schedule reconcile | 0.897 / 0.924 / 2.422 | — |
| initial sidebar | 65.987 / 74.425 / 81.628 | — |
| app query + SQL prepare | 1.302 / 1.792 / 2.399 | — |
| SQL → first matching row | 1.799 / 2.283 / 2.928 | — |
| SQL → complete prefix (inclusive) | 26.926 / 29.379 / 29.574 | — |
| membership scan (inclusive) | 2874.764 / 2940.913 / 4336.813 | — |
| scratch writes (inside full scan) | 54.343 / 56.566 / 129.092 | — |
| prefix metadata hydration (inside prefix) | 17.602 / 19.282 / 20.006 | — |
| app row projection | 0.009 / 0.011 / 0.040 | — |
| first draw → flush return | 0.303 / 0.314 / 0.343 | — |
| Rust entry → observed frame (wall clock) | 110.930 / 119.099 / 141.275 | — |
| flush return → observed frame (signed wall bridge) | -0.003 / 0.017 / 0.049 | — |
| migration (when required) | not recorded | — |

### database_cache_warm, 300,000 articles, n=20
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 22.744 / 32.647 / 33.311 | 33.224 |
| PTY setup + launch → confirmed count frame | 310.922 / 311.928 / 313.067 | 312.901 |
| spawn → Rust entry (wall clock) | 2.515 / 2.654 / 3.076 | 2.855 |
| CLI + profile path | 0.251 / 0.273 / 0.314 | 0.301 |
| configuration load/validate | 0.096 / 0.101 / 0.156 | 0.156 |
| profile lock | 0.016 / 0.018 / 0.028 | 0.020 |
| SQLite handle + post-check setup | 0.072 / 0.079 / 0.104 | 0.098 |
| schema check | 0.299 / 0.317 / 0.471 | 0.446 |
| retention policy | 0.070 / 0.075 / 0.102 | 0.096 |
| schedule reconcile | 0.303 / 0.320 / 0.447 | 0.383 |
| initial sidebar | 8.508 / 13.012 / 16.304 | 15.752 |
| app query + SQL prepare | 0.314 / 0.373 / 0.995 | 0.514 |
| SQL → first matching row | 0.358 / 0.487 / 1.149 | 0.694 |
| SQL → complete prefix (inclusive) | 3.932 / 5.088 / 5.889 | 5.761 |
| membership scan (inclusive) | 240.810 / 250.978 / 283.979 | 274.457 |
| scratch writes (inside full scan) | 47.606 / 52.695 / 67.689 | 64.416 |
| prefix metadata hydration (inside prefix) | 1.814 / 3.669 / 4.148 | 4.111 |
| app row projection | 0.009 / 0.009 / 0.012 | 0.012 |
| first draw → flush return | 0.267 / 0.295 / 0.384 | 0.366 |
| Rust entry → observed frame (wall clock) | 19.950 / 29.949 / 30.597 | 30.372 |
| flush return → observed frame (signed wall bridge) | -0.049 / 0.021 / 0.073 | 0.073 |
| migration (when required) | not recorded | — |

### database_cache_warm, 1,000,000 articles, n=20
| Boundary or duration | min / median / max (ms) | p95 (when n ≥ 20) |
|---|---:|---:|
| PTY setup + launch → first populated frame | 34.455 / 49.611 / 57.946 | 50.385 |
| PTY setup + launch → confirmed count frame | 462.075 / 537.395 / 539.048 | 538.906 |
| spawn → Rust entry (wall clock) | 2.530 / 2.649 / 2.995 | 2.967 |
| CLI + profile path | 0.261 / 0.281 / 0.336 | 0.324 |
| configuration load/validate | 0.098 / 0.104 / 0.148 | 0.137 |
| profile lock | 0.017 / 0.018 / 0.023 | 0.020 |
| SQLite handle + post-check setup | 0.078 / 0.082 / 0.105 | 0.088 |
| schema check | 0.309 / 0.317 / 0.373 | 0.356 |
| retention policy | 0.161 / 0.170 / 0.204 | 0.200 |
| schedule reconcile | 0.852 / 0.907 / 1.089 | 0.947 |
| initial sidebar | 19.869 / 29.513 / 37.853 | 35.468 |
| app query + SQL prepare | 0.341 / 0.446 / 1.658 | 1.595 |
| SQL → first matching row | 0.490 / 0.618 / 2.049 | 1.819 |
| SQL → complete prefix (inclusive) | 1.941 / 2.389 / 3.983 | 3.715 |
| membership scan (inclusive) | 428.809 / 459.955 / 488.375 | 476.705 |
| scratch writes (inside full scan) | 76.656 / 89.047 / 121.270 | 111.477 |
| prefix metadata hydration (inside prefix) | 0.881 / 1.297 / 2.713 | 1.746 |
| app row projection | 0.009 / 0.009 / 0.013 | 0.010 |
| first draw → flush return | 0.280 / 0.299 / 0.354 | 0.329 |
| Rust entry → observed frame (wall clock) | 31.516 / 46.955 / 55.210 | 47.404 |
| flush return → observed frame (signed wall bridge) | -0.017 / 0.021 / 0.090 | 0.077 |
| migration (when required) | not recorded | — |
