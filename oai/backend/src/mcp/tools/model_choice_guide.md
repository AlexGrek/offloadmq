# Model choice guide: Refine vs No Refine

Benchmark batch from December 13, 2026: 36 completed images across 18 identical prompts, comparing

- **Refine:** `imggen.krea2_turbo_qwen`
- **No Refine:** `imggen.krea2_turbo_no_refine`

The prompts cover photorealism, smartphone photography, logos, game screenshots, complex compositions, macro photography, emotional atmosphere and artistic styles.

**Bottom line:** make **No Refine the default**. Use **Refine** for abstract emotional concepts, cinematic storytelling and underspecified creative prompts.

## 1. Generation performance

| | Average | Median |
|---|---|---|
| Refine | 55.27 s | 48.96 s |
| No Refine | 23.52 s | 23.80 s |

No Refine is 2.35× faster on average, saving about 57.4% of generation time. It was faster in every one of the 18 paired tasks. Both models completed all 18 jobs successfully.

## 2. Visual comparison — all 18 tasks

All 36 generated previews were inspected, rather than judging from prompts alone. Winners prioritize prompt adherence, visual coherence and suitability for the requested task, independently of generation speed.

| Task | Refine | No Refine | Quality winner |
|---|---|---|---|
| Hokusai-style illustration | 39.0 s | 23.8 s | No Refine |
| Van Gogh-style painting | 37.0 s | 23.8 s | No Refine |
| Festival euphoria | 49.0 s | 25.0 s | Refine |
| Autumn melancholy | 45.0 s | 21.9 s | Refine |
| Sourdough macro | 37.0 s | 21.9 s | Tie |
| Mechanical watch macro | 49.0 s | 23.8 s | Tie |
| Golden retriever | 51.8 s | 25.0 s | No Refine |
| Snowy mountain cabin | 87.0 s | 25.1 s | Tie |
| Complex sci-fi spaceport | 39.7 s | 4.7 s | Refine |
| Clockmaker's workshop | 64.0 s | 28.0 s | Refine |
| Coffee brand logo | 85.9 s | 21.0 s | Refine |
| Technology brand logo | 41.9 s | 21.8 s | Tie |
| City-builder screenshot | 39.5 s | 19.9 s | Refine |
| Action RPG screenshot | 55.7 s | 19.8 s | Tie |
| Male mirror selfie | 59.8 s | 31.8 s | No Refine |
| Female smartphone selfie | 47.8 s | 31.8 s | No Refine |
| UGC cooking video still | 61.8 s | 31.2 s | Refine |
| Earbuds unboxing | 104.3 s | 23.1 s | Tie |

Quality results: Refine wins 7, No Refine wins 5, 6 ties. Refine has a modest quality advantage overall, but not nearly enough to justify its additional computational cost for every task.

## 3. Analysis by task category

### Emotional and abstract prompts — Refine wins

This is where the refinement workflow demonstrates its clearest advantage.

- **Autumn melancholy:** No Refine produced an almost empty brown plain with atmospheric haze. Refine produced a richly layered valley with golden autumn foliage, volumetric light and convincing atmospheric perspective.
- **Festival euphoria:** No Refine generated a conventional concert photograph showing a crowd with raised hands. Refine placed the viewer among laughing, dancing people, with expressive faces, motion blur and more convincing human emotion.

Refinement appears better at translating abstract emotional instructions into concrete visual storytelling.

### Smartphone photography and selfies — No Refine wins

No Refine frequently produces images that look more like genuine casual photography.

- **Male selfie:** No Refine uses a natural one-handed phone position. Refine introduces an awkward overlapping two-handed grip.
- **Female selfie:** No Refine has more convincing amateur framing and smartphone-like exposure. Refine looks closer to a professionally composed portrait.
- **Earbuds:** nearly identical quality despite a 4.5× generation-time difference.
- **Cooking UGC:** Refine wins narrowly because the other version introduces an unnecessary smartphone into the subject's hand.

Refine can make an intentionally amateur photograph look excessively composed.

### Macro photography — Tie

Both models are remarkably capable here.

- The sourdough images have almost identical levels of convincing crust texture, air pockets, salt crystals and melting butter.
- The watch images both render metallic brushing, gear teeth, jewel bearings and blued screws convincingly. Neither handles the requested serial number perfectly: Refine introduces inconsistent digits, while No Refine repeats the correct number several times.

There is no compelling visual evidence that refinement consistently improves microscopic detail.

### Logos and graphic design — Refine, narrowly

Both models correctly generated the requested brand names (KITSUNE LABS; NORTH STAR ROASTERY EST. 2024). The fox logos are nearly equivalent, with slightly different geometric interpretations.

The refined coffee logo better preserves the requested two-color palette and has more elegant typography. However, No Refine produces a more conventional circular badge with an enclosing border.

For logo ideation, the faster model is already highly capable. Neither output is actual vector artwork.

### Game screenshots — Refine, narrowly

- **City builder:** a meaningful difference. Refine generated a more colorful and polished village, with correctly labeled Wood, Stone and Gold interface elements. No Refine generated the corresponding icons but without labels. Neither produced convincing numerical resource counters.
- **Action RPG:** both models correctly generated FROST WARDEN, health bars, stamina bars, snowy environments and a glowing sword. Refine makes the giant significantly more imposing, but crops its head. No Refine provides a better-framed complete enemy.

Both are surprisingly capable of generating plausible video game screenshots.

### Artistic style imitation — No Refine wins

- **Hokusai:** the prompt explicitly requested a solitary astronaut. Refine generated two astronauts. No Refine generated one, while also delivering a stronger Great Wave-inspired composition.
- **Van Gogh:** stylistically convincing in both versions, but No Refine better communicates rain through umbrellas, wet surfaces and reflections.

Refinement does not necessarily improve artistic fidelity and may introduce unwanted subjects.

### Complex, highly descriptive prompts — Refine, narrowly

Both models handled the clockmaker and spaceport prompts exceptionally well. The spaceport images include the inspector, traveler, luggage, glowing fern, brass instruments, departure board and vaulted architecture. However, both fail the hovering-cart requirement, rendering wheels instead, and both have garbled signage.

Refine produces slightly more convincing narrative composition, but the improvement is considerably smaller than expected.

## 4. Capability comparison

Qualitative assessments from this particular sample, not standardized benchmark scores (out of 10).

| Capability | Refine | No Refine |
|---|---|---|
| Emotional storytelling | 9.5 | 7.5 |
| Complex compositions | 9.0 | 8.5 |
| Photorealism | 9.0 | 9.0 |
| Natural smartphone photos | 8.5 | 9.5 |
| Microtextures | 9.0 | 9.0 |
| Typography and logos | 9.0 | 8.5 |
| Artistic style fidelity | 8.0 | 9.0 |
| Game screenshots | 9.0 | 8.5 |
| Generation efficiency | 4.3 | 10.0 |

## 5. Computational efficiency

At the measured average generation times, assuming sequential execution:

| Workload | Refine | No Refine |
|---|---|---|
| 10 images | 9.2 min | 3.9 min |
| 100 images | 1.54 h | 39.2 min |
| 1,000 images | 15.35 h | 6.53 h |
| Images per hour | 65 | 153 |

For roughly the same execution time, you could generate two No Refine candidates and select the better one instead of generating a single Refine image. That could yield better practical results than refinement itself, although that strategy has not been tested here.

## 6. Recommended default routing

| Generation task | Default model |
|---|---|
| General photography | No Refine (`imggen.krea2_turbo_no_refine`) |
| Portraits and selfies | No Refine |
| Product photography | No Refine |
| Wallpapers | No Refine |
| Macro photography | No Refine |
| Logo ideation | No Refine |
| Game assets | No Refine |
| Specific artistic styles | No Refine |
| Abstract emotional concepts | Refine (`imggen.krea2_turbo_qwen`) |
| Cinematic storytelling | Refine |
| Underspecified creative prompts | Refine — worth testing further |

## Conclusion

Make No Refine the default image generation workflow. Refinement does not appear to consistently improve rendering quality, textures, photorealism or typography. Its clearest benefit is in interpreting emotional concepts and constructing richer visual narratives, and in some cases it actively compromises prompt adherence. The results are consistent with refinement behaving more like a creative prompt interpreter than a universal image quality improvement.
