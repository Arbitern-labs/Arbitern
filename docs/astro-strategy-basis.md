# Astro 卡片倉位投影

`StrategyPositions` 的 `entry_price` 是當前賬務 reset 之後所有已歸屬開倉成交的累計成交額除以累計開倉數量。部分平倉不會按剩餘倉位比例縮減這筆開倉統計；後續開倉會繼續加入分子和分母。因此，開倉 `10 @ 100`、平倉 `5`、再開倉 `5 @ 200` 的剩餘數量爲 `10`，`entry_price` 爲 `2000 / 15`。

卡片數量仍由 `Episode` 投影計算，包含基幣手續費對實際數量的影響。開倉成交價格只要有一筆未知，均價保持未知，直到該筆開倉的價格被事實回放補齊；未知平倉價格不會污染已知的開倉均價。Strategy Position Reset 清除該卡片均價；舊賬本事件按 reset cutoff 不能恢復均價。`position_rate` 在 reset/force-calc 後保留，手動倉位重設在兩腿均爲正時按新數量更新。

`position_rate` 是 Astro 的開倉事實緩存：兩腿均有正數量時，在開倉進度變化後記錄 `long_quantity / short_quantity`；平倉只改變當前數量，不改寫緩存。它按卡片和兩腿身份存儲，可由不可變賬本事件重放重建。
