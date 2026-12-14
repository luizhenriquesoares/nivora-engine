"""Generate the Barcelona report from the twelve validated conversions."""
from pathlib import Path
import json,csv
rows=list(map(json.loads,Path("runs.jsonl").read_text().splitlines()))
tools=['Nivora','PDAL','Potree']
src=json.loads((Path(__file__).parent/'originals.json').read_text())
assert len(rows)==12 and {(r['file'],r['tool']) for r in rows}=={(f,t) for t in tools for f in src}
for r in rows:
    v=r['validation']
    assert v['classes_equal'] and v['points']==src[r['file']]['points'] and v['epsg']==25831
    if r['tool']=='Nivora':assert v['matching_window_points']>0
    if r['tool']!='Potree':
        assert not v['different_byte_sums'] and v['max_bounds_delta']<0.00001
with open('runs.csv','w') as f:
    w=csv.DictWriter(f,fieldnames=list(rows[0])[:-1],extrasaction='ignore')
    w.writeheader();w.writerows(rows)
totals={}
points=sum(x['points'] for x in src.values())
size=sum(x['bytes'] for x in src.values())
for t in tools:
    a=[x for x in rows if x['tool']==t]
    sec=sum(x['seconds'] for x in a)
    totals[t]=dict(seconds=sec,cpu_s=sum(x['cpu_s'] for x in a),rss_mib=max(x['rss_mib'] for x in a),output_bytes=sum(x['output_bytes'] for x in a),million_pts_s=points/sec/1e6)
print(points,size,totals)
Path('summary.json').write_text(json.dumps(totals,indent=2))
def fmt(x,n=2):
    return f'{x:,.{n}f}'.replace(',','X').replace('.',',').replace('X','.')
def pct(a,b,key):return fmt((1-totals[a][key]/totals[b][key])*100,1)
names=dict(Nivora='Nivora · COPC',PDAL='PDAL · COPC',Potree='PotreeConverter · 2.0')
s=f"""# Nivora Engine 0.2 | Barcelona

**{fmt(points,0)} pontos em quatro folhas completas** · {fmt(size/1e6)} MB de LAZ · EPSG 25831 · 14 de dezembro de 2026

A v0.2 processou as quatro folhas em **{fmt(totals['Nivora']['seconds'])} s**. O tempo caiu {pct('Nivora','Potree','seconds')}% frente ao PotreeConverter e {pct('Nivora','PDAL','seconds')}% frente ao PDAL. O pico de RSS da série ficou {pct('Nivora','Potree','rss_mib')}% abaixo do PotreeConverter. A comparação direta para quem precisa entregar COPC é com o PDAL. O PotreeConverter produz uma octree própria sem compressão nesta configuração.

| Conversor e saída | Tempo total (s) | CPU total (s) | Pico RSS (MiB) | Saída (MB) | Milhões de pts/s |
|---|---:|---:|---:|---:|---:|
"""
for t,x in totals.items():
    s+=f"| {names[t]} | {fmt(x['seconds'])} | {fmt(x['cpu_s'])} | {fmt(x['rss_mib'],1)} | {fmt(x['output_bytes']/1e6)} | {fmt(x['million_pts_s'],3)} |\n"
s+="""
## Tempo de parede por folha

| LAZ | Pontos | Nivora (s) | PDAL (s) | PotreeConverter (s) |
|---|---:|---:|---:|---:|
"""
for f,m in src.items():
    s+='| '+f+' | '+fmt(m['points'],0)+' | '+' | '.join(fmt(next(r['seconds'] for r in rows if r['file']==f and r['tool']==t)) for t in tools)+' |\n'
old=[r for r in map(json.loads,(Path(__file__).parent/'v01.jsonl').read_text().splitlines()) if r['tool']=='Nivora']
assert len(old)==4
prev=sum(r['seconds'] for r in old)
peak=max(r['rss_mib'] for r in old)
s+=f"""
## Evolução do motor

A v0.1 levou {fmt(prev)} s e atingiu {fmt(peak,1)} MiB na sessão anterior com os mesmos originais. A v0.2 usou {fmt(100*(1-totals['Nivora']['seconds']/prev),1)}% menos tempo e {fmt(100*(1-totals['Nivora']['rss_mib']/peak),1)}% menos memória de pico. O tempo acumulado de CPU passou de {fmt(sum(r['cpu_s'] for r in old))} s para {fmt(totals['Nivora']['cpu_s'])} s (+{fmt((totals['Nivora']['cpu_s']/sum(r['cpu_s'] for r in old)-1)*100,1)}%). Esse aumento pode importar quando o preço depende de CPU consumida. Trata-se de uma comparação histórica. As duas versões usam compressão paralela, mas a v0.2 também lê os registros em paralelo e evita expandir e gravar em disco cada ponto antes da indexação.

## Memória e validação espacial

| Folha | Nivora (MiB) | PDAL (MiB) | Potree (MiB) | Registros idênticos na janela |
|---|---:|---:|---:|---:|
"""
for f in src:
    group={r['tool']:r for r in rows if r['file']==f}
    s+='| '+f+' | '+' | '.join(fmt(group[t]['rss_mib'],1) for t in tools)+' | '+fmt(group['Nivora']['validation']['matching_window_points'],0)+' |\n'
s+="""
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
"""
Path('Barcelona.md').write_text(s)
