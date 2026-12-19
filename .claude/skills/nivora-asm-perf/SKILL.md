---
name: nivora-asm-perf
description: Otimização de baixo nível da Nivora Engine (Rust LAZ→COPC) no nível do processador — layout de memória e cache, SIMD (NEON/SSE/AVX2) com detecção em tempo de execução, leitura do assembly gerado, intrínsecos e, só em último caso, asm inline. Use ao acelerar laços quentes (codec dos temporários, Morton/octree, deduplicação, decodificação LAZ), reduzir RAM por estrutura ou investigar por que um trecho não vetoriza. Exige saída COPC idêntica byte a byte e medição antes/depois.
---

# Otimização no nível do processador — Nivora Engine

Objetivo: tirar desempenho e memória do hardware sem mudar um byte da saída.
A ordem importa: **medir → classificar o gargalo → mudar uma coisa → provar
que a saída é igual → medir de novo.**

## 1. Classifique o gargalo antes de tocar em código

Rode uma conversão representativa e compare:

```bash
/usr/bin/time -l target/release/nivora convert IN.laz -o OUT.copc.laz --wkt X.wkt --partition --ram-mib 1024 --spill-dir DIR
```

- **Disco**: tempo de parede ≫ tempo de CPU (`user+sys`), carga baixa no
  `uptime`, bytes/s bem abaixo do disco. Otimizar CPU aqui não adianta;
  ataque padrão de E/S (gravações sequenciais, menos fsync, menos bytes).
- **CPU**: `user+sys ≈ parede × núcleos`. Vá para o perfil (seção 2).
- **Memória**: `peak_rss_mib`, `--features memtrace` (heap vivo, reservado
  pelo malloc, histograma de alocações grandes) e `vmmap --summary $PID`.
  Diferença grande entre heap vivo e RSS = cache do alocador/fragmentação,
  não estrutura de dados.

Registre os números de partida (3 rodadas, mediana) antes de mudar algo.

## 2. Ache o laço quente

- macOS: `samply record target/release/nivora convert …` (perfil com pilhas;
  instale com `cargo install samply` se faltar). Linux: `perf record -g`.
- Compile o perfil com símbolos: `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --release`.
- Candidatos conhecidos na Engine:
  - `fast/spill.rs`: `encode_block` / `decode_block` (planos de bytes,
    zigzag, deltas de GPS e cor), `Router::walk`, `Seen::insert`, `Grid`.
  - `fast.rs`: `spread`/`morton`, `Cloud::split`, cálculo de códigos.
  - decodificação LAZ (crate `laz`, vendorizada em `vendor/laz`).

## 3. Leia o assembly gerado

```bash
cargo install cargo-show-asm   # uma vez
cargo asm --release --bin nivora "nivora::fast::spill::encode_block" --rust
```

Procure: verificações de limite dentro do laço (`panic_bounds_check`),
laços que não vetorizaram (instruções escalares onde deveria haver
`ld1`/`uzp`/`tbl` no ARM ou `vpshufb`/`vpmovzx` no x86), divisões, chamadas
a `memcpy` pequenas, `realloc` em laço.

Correções típicas, nesta ordem de preferência:
1. Reescrever para o LLVM vetorizar sozinho: `chunks_exact`, iteradores com
   `zip`, fatias pré-cortadas no tamanho exato, acumuladores locais,
   sem dependência entre iterações.
2. Layout de dados: estrutura de arrays (SoA) em vez de array de estruturas,
   campos quentes juntos numa linha de cache (64 B; no Apple M, 128 B),
   `#[repr(C)]`/alinhamento quando ajudar, tipos menores (u32 em vez de
   usize/u64) em estruturas que existem aos milhões (`Slot`, extents).
3. Intrínsecos via `std::arch` (seção 4).
4. `core::arch::asm!` só se intrínsecos não expressarem a instrução, com
   comentário `// SAFETY:` e teste diferencial.

## 4. SIMD portátil e seguro

Os binários de release rodam em Windows, Linux e macOS (x86-64 e ARM64):
**nunca** dependa de `-C target-cpu=native` no binário distribuído.

- ARM64 (Apple M, Graviton): NEON é obrigatório no aarch64 — pode usar
  `core::arch::aarch64` sob `#[cfg(target_arch = "aarch64")]`.
- x86-64: SSE2 é garantido; AVX2/BMI2 exigem detecção em tempo de execução:

```rust
#[cfg(target_arch = "x86_64")]
if std::arch::is_x86_feature_detected!("avx2") {
    // SAFETY: AVX2 verificado acima.
    return unsafe { encode_planes_avx2(raw, n, w, out) };
}
encode_planes_scalar(raw, n, w, out)
```

- Mantenha **sempre** a versão escalar como referência e um teste que
  compare escalar × SIMD em entradas aleatórias de vários tamanhos
  (incluindo n=0, n=1, não múltiplos de 16/32) e nos extremos (i32::MIN,
  u16::MAX, NaN em GPS como bits).
- Morton/`spread`: em x86 com BMI2, `_pdep_u64` substitui as máscaras; no
  ARM, mantenha as máscaras ou use tabela. Meça — `pdep` é lento em Zen 1/2.

## 5. Memória no nível do hardware

- Páginas: Apple M usa páginas de 16 KiB; buffers grandes alinhados a isso
  devolvem memória ao sistema com menos fragmentação.
- Reaproveite buffers grandes (pool por tamanho) em vez de alocar e liberar
  por lote: menos page faults, menos `realloc`, RSS estável.
- Prefetch (`core::arch::aarch64::_prefetch` / `_mm_prefetch`) só em
  acessos irregulares comprovados no perfil (ex.: descida da octree).
- Estruturas que crescem com a nuvem (grades de ocupação, índices de
  partições, extents) precisam entrar no orçamento do `--ram-mib`.

## 6. Prova de equivalência (obrigatória)

1. `cargo fmt && cargo clippy --release --all-targets` sem avisos novos.
2. `cargo test --release` passando (inclui `ram.rs`, `partition.rs`,
   `legacy.rs`).
3. Saída byte a byte igual à versão anterior em dados reais: compare o
   SHA-256 do COPC (zerando o GUID em `[58..90]` se gerado de novo) em pelo
   menos um tile ICGC (PF8), um USGS (PF1→PF6) e o Anoeta/mosaico.
4. Medição antes/depois, 3 rodadas, mediana, mesma máquina ociosa — tempo,
   `peak_rss_mib` e bytes de temporários. Relate os números honestamente,
   inclusive quando o ganho for pequeno ou nulo.

## 7. O que não fazer

- Não troque correção por velocidade: nada de `unsafe` sem teste
  diferencial, nada de mudar a ordem dos pontos ou o resultado do octree.
- Não otimize o que não aparece no perfil.
- Não publique binários compilados com `target-cpu=native`.
- Não meça com outra conversão pesada rodando ao lado.
