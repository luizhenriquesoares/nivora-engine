# Nivora Engine 0.2

Conversor local de LAS/LAZ 1.4 com formatos de ponto 6, 7 ou 8 para COPC. Protótipo em Rust, testado em macOS arm64. O caminho rápido usa las, laz, Rayon e copc-core. O módulo src/fast.rs monta a octree e escreve COPC diretamente. A rota em disco usa copc-writer. Não requer PDAL, PotreeConverter, servidor ou conta cloud para converter.

## Compilar e converter

```sh
cargo build --release --locked
cargo test --release --locked
target/release/nivora convert /dados/430583.laz --wkt benchmark/25831.wkt --output 430583.copc.laz
```

O WKT fornecido só se aplica às folhas verificadas em ETRS89 / UTM 31N, EPSG 25831. A ferramenta não reprojeta coordenadas. Se o LAS já tem WKT incorporado ele prevalece. Caso contrário forneça o WKT correspondente ao seu arquivo, pois o CLI só faz uma verificação superficial de sintaxe. Omitir o WKT quando só há GeoTIFF gera erro.

- Use um caminho de saída novo terminado em .copc.laz. A publicação ocorre após verificar contagem e presença do registro COPC, sem substituir destino existente.

## Paralelismo e memória

- O modo rápido divide a leitura em blocos de 100.000 registros com leitores independentes. Os pontos ficam no formato binário original e a octree particiona índices de 32 bits. Uma grade de 128 células por eixo seleciona amostras internas. Cada nó é comprimido em paralelo com outros nós, alimentando o compressor em grupos de até 2.048 registros. A ordem de gravação é independente da ordem das threads.
- Use `--threads 6` para escolher o número de threads do Rayon. O padrão usa as CPUs lógicas disponíveis. O limite alvo por nó é 100.000 pontos, ajustável por `--node-size`. Evite limites muito pequenos, que multiplicam os nós. O modo rápido gera uma página de hierarquia e rejeita subdivisão além do nível 30.
- `--packed-mib 1024` é o padrão. O orçamento vale para a soma dos registros **descomprimidos** da entrada. O RSS também inclui índices, buffers e threads. Não é um limite rígido. Se os registros ultrapassam esse orçamento, o programa seleciona o modo em disco. Para forçá-lo use `--packed-mib 0`. Esse modo usa lotes de 65.536 registros e mapeia temporários em memória. O RSS pode ser maior mesmo nesse modo.
- No modo em disco, reserve espaço tanto em TMPDIR (índices) quanto no destino. `--spill-dir` move o arquivo temporário de registros. Uma interrupção abrupta pode deixar arquivos temporários. Não há retomada de conversão.
- Verifique o cabeçalho de entrada antes de processar dados externos. O modo rápido usa os limites XYZ declarados na entrada. O motor suporta os formatos LAS 1.4 6–8 com WKT, lê classe e bit de sobreposição separadamente e mantém os descritores Extra Bytes regulares. Não é uma cópia arquivística de VLRs, EVLRs, datas ou metadados personalizados. Guarde o original.

## Benchmark

Consulte [Barcelona.md](benchmark/Barcelona.md), [CSV](benchmark/runs.csv) e [medições e validações](benchmark/runs.jsonl). O conjunto não inclui os LAZ ou derivados volumosos. Os hashes em benchmark/originals.json identificam as entradas.

Quatro folhas originais LiDAR Territorial v3r1 © ICGC, 2021–23. Licença CC BY 4.0, https://creativecommons.org/licenses/by/4.0/ . Substitua ID por 430583, 430584, 431583 ou 431584, salvando cada arquivo como ID.laz no diretório de entrada.
https://datacloud.icgc.cat/datacloud/lidar-territorial/laz_unzip/full10km4358/lidar-territorial-v3r1-full1kmID-2021-2023.laz
PDAL 2.10.0, pacote conda-forge osx-arm64 libpdal-core-2.10.0-h0a9ed1f_0, com bibliotecas locais GDAL 3.12.2 e PROJ 9.8.1 do Rasterio 1.5.2, geotiff 1.7.4 e libxml2-16. Para repetir, pode usar uma instalação PDAL com readers.las, writers.las e writers.copc. O script espera os executáveis como argumentos e resolve os caminhos.
PotreeConverter do commit db42c63da3d3f4c620e4c110479076b39536175e. Formato 2.0. Patch mac.patch específico para este Mac. A biblioteca padrão da Apple não oferece aqui as políticas de execução usadas pelo projeto. O patch retira TBB, troca algumas chamadas por versões sequenciais, usa mmap e fseeko, substitui a telemetria interna e desativa o monitor interno de memória. Os workers próprios continuam ativos. O patch usa constantes de hardware deste Mac e serve só para reprodução local. O benchmark mede o processo pelo sistema operacional.

## Repetir em pasta vazia

Partindo do diretório do projeto já compilado, com Python 3.12, PDAL e PotreeConverter instalados, ajuste os caminhos abaixo. Configure PROJ_DATA e GDAL_DATA se necessário. Escolha um volume temporário com espaço suficiente. Para reproduzir a condição de memória, aponte TMPDIR para um disco em RAM vazio. Não use Python com -O, pois desativa validações.

```sh
python3.12 -m venv .venv
.venv/bin/python -m pip install -r benchmark/requirements.txt
.venv/bin/python benchmark/smoke.py
mkdir serie-nova
cd serie-nova
export TMPDIR=/caminho/temporario
../.venv/bin/python ../benchmark/bench.py /dados /caminho/pdal /caminho/PotreeConverter
../.venv/bin/python ../benchmark/report.py
```

O script usa os quatro arquivos do manifesto, confere os hashes e executa as conversões em série. As saídas temporárias são descartadas após a verificação. Se interrompido, o script pula os pares já registrados. Use uma pasta nova se trocar binário, configuração ou dados. O relatório automático contém texto específico ao hardware e aos testes desta sessão. Para outros ambientes, utilize os resultados numéricos e ajuste o texto.

A ordem da série está em runs.jsonl. A folha 430583 foi testada inicialmente com blocos de 500.000 e repetida no final com 100.000. O piloto está em pilot.json e não entra nos totais. Os dados históricos ficam em v01.jsonl. A variável TOOLS aceita uma lista de nomes separados por espaço, entre Nivora, PDAL e Potree. O script sem filtro alterna a ordem por folha.
