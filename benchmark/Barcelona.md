# Nivora Engine 0.2 | Barcelona

**89.231.518 pontos em quatro folhas completas** · 1.300,98 MB de LAZ · EPSG 25831 · 14 de dezembro de 2026

A v0.2 processou as quatro folhas em **13,57 s**. O tempo caiu 63,6% frente ao PotreeConverter e 86,0% frente ao PDAL. O pico de RSS da série ficou 46,4% abaixo do PotreeConverter. A comparação direta para quem precisa entregar COPC é com o PDAL. O PotreeConverter produz uma octree própria sem compressão nesta configuração.

| Conversor e saída | Tempo total (s) | CPU total (s) | Pico RSS (MiB) | Saída (MB) | Milhões de pts/s |
|---|---:|---:|---:|---:|---:|
| Nivora · COPC | 13,57 | 97,59 | 1.282,8 | 1.383,77 | 6,575 |
| PDAL · COPC | 96,68 | 147,16 | 2.068,8 | 1.501,25 | 0,923 |
| PotreeConverter · 2.0 | 37,33 | 220,38 | 2.393,2 | 3.837,79 | 2,390 |

## Tempo de parede por folha

| LAZ | Pontos | Nivora (s) | PDAL (s) | PotreeConverter (s) |
|---|---:|---:|---:|---:|
| 430583.laz | 22.701.992 | 3,48 | 22,23 | 9,07 |
| 430584.laz | 22.377.481 | 3,36 | 25,86 | 9,10 |
| 431583.laz | 21.904.304 | 3,40 | 23,01 | 9,06 |
| 431584.laz | 22.247.741 | 3,34 | 25,58 | 10,09 |

## Evolução do motor

A v0.1 levou 56,30 s e atingiu 1.558,4 MiB na sessão anterior com os mesmos originais. A v0.2 usou 75,9% menos tempo e 17,7% menos memória de pico. O tempo acumulado de CPU passou de 86,23 s para 97,59 s (+13,2%). Esse aumento pode importar quando o preço depende de CPU consumida. Trata-se de uma comparação histórica. As duas versões usam compressão paralela, mas a v0.2 também lê os registros em paralelo e evita expandir e gravar em disco cada ponto antes da indexação.

## Memória e validação espacial

| Folha | Nivora (MiB) | PDAL (MiB) | Potree (MiB) | Registros idênticos na janela |
|---|---:|---:|---:|---:|
| 430583.laz | 1.282,8 | 2.039,7 | 2.391,0 | 325.537 |
| 430584.laz | 1.255,8 | 2.060,8 | 2.393,2 | 278.817 |
| 431583.laz | 1.226,5 | 1.985,9 | 2.313,3 | 258.778 |
| 431584.laz | 1.249,5 | 2.068,8 | 2.357,2 | 262.664 |

## O que foi verificado

- As quatro entradas foram identificadas por SHA-256. Cada ferramenta recebeu os arquivos originais inteiros, sem recorte, interpolação ou regravação.
- As 12 saídas passaram nos testes de contagem, referência espacial e histograma completo das classes. Na Nivora, a leitura dos bytes LAS 1.4 mantém a classe 12 independente do bit de sobreposição.
- Os oito COPC foram lidos integralmente com laspy e também consultados no nível zero via CopcReader. Os limites XYZ coincidiram. As somas de bytes por atributo coincidiram para RGB, NIR, intensidade e Distance após normalizar Distance para float64. Essa checagem agregada não prova identidade ponto a ponto. Para cada COPC da Nivora, uma consulta espacial de 100 × 100 m no centro da folha também foi comparada com uma varredura independente do LAZ. Os registros completos de 42 bytes foram ordenados e conferidos byte a byte.
- No Potree, verificamos os metadados, o tamanho dos registros e a cobertura dos intervalos físicos únicos da hierarquia. Não comparamos todos os atributos com os COPC.
- Em teste separado com três nuvens sintéticas de 70.001 pontos, os formatos 6, 7 e 8 passaram na comparação de todos os bytes dos registros após ordenação por X.

## Como interpretar

MacBook Air M4, 16 GiB, macOS arm64, Rust release, PDAL 2.10.0, PotreeConverter com adaptação para macOS descrita no README. Uma conversão válida por par de folha e ferramenta, em série. A primeira folha da Nivora foi repetida com a configuração final após o piloto de 500 mil registros por bloco. Somente a versão com blocos de 100 mil entra na tabela. Cache sem controle e ordem não aleatória. Não são réplicas estatísticas. A carga normal do Mac, incluindo atividade de desenvolvimento, pode afetar os tempos.

Leitura no SSD, saídas e arquivos de trabalho no mesmo disco virtual de 2,5 GiB em RAM. O pico é o maior RSS de um processo filho, sem somar o disco virtual ou o validador. O tempo de parede inclui inicialização e escrita até o encerramento, sem fsync forçado. CPU soma os tempos de usuário e sistema em todas as threads. A validação ficou fora do cronômetro. MB decimais e MiB binários.

A medição cobre processamento local. Para dimensionar um servidor, repita em Linux com SSD real, várias rodadas e os mesmos limites de CPU e memória. O resultado não mede latência no navegador, custo de nuvem ou qualidade visual.

Fonte dos dados — LiDAR Territorial v3r1 © ICGC 2021–2023, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Detalhes de reprodução no README.
