# ADR 0002 — Fontes de catálogo, snapshot e chave de oferta

- **Estado:** proposta, versão 2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-25`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 7, 8, 9 e 10.

## Contexto

Uma fonte M3U VOD pode ter 500 mil entradas. Ela muda sem aviso: itens entram, saem e voltam, títulos são corrigidos, a ordem das linhas muda e o mesmo título aparece várias vezes em qualidades diferentes. Muitas URLs levam usuário e senha no caminho ou na query.

O resto do pipeline precisa de uma identidade estável por item e de um estado atual que nunca seja meio velho e meio novo. A revisão da versão 1 mostrou três falhas: a chave dependia de unicidade no snapshot inteiro (degraus `tvg-id` único e ordinal), o que exige olhar todas as linhas e permite que uma decisão humana troque de dono; a geração pendente não tinha dono, então job e upload podiam se sobrepor; e os leitores podiam misturar gerações entre duas instruções.

## Decisão

1. **Nome da área:** `catalog_sources`. Job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`, eventos `CatalogSource*`, tabelas `ps_catalog_*`. `SourceImport` já existe e é outra coisa.
2. **Ponto de entrada único** para job, disparo manual e upload, com lock por fonte no processo.
3. **Posse durável.** Na primeira diferença, uma transação aloca a geração (`last_generation + 1`) e grava o snapshot `pending` com `owner_token`, `lease_expires_at`, `base_generation` e `config_revision`. Toda escrita, o descarte e a publicação conferem o token. A recuperação só toma snapshot com lease vencido. Um índice único parcial impede dois snapshots `pending`/`discarding` por fonte.
4. **Estágio com vigência semiaberta.** Ofertas e variantes têm `[de, até)` em gerações. O estágio grava linhas novas com `de = g` e fecha as antigas com `até = g`. Pela regra `de <= G AND (até IS NULL OR G < até)`, nada disso é visível antes da publicação. A publicação só troca estados e ponteiro, numa transação de custo fixo.
5. **Leitura consistente.** Ponteiro ativo e linhas são lidos na mesma instrução SQL. O cursor de página carrega a geração e é recusado se ela mudou.
6. **Snapshot falho não muda nada.** O descarte apaga e reabre as linhas da geração em lotes limitados e retomáveis (estado `discarding`) e termina em `failed`.
7. **Sem ciclo de FK.** O ponteiro do snapshot ativo não tem FK. A coerência vem do `CHECK` de nulidade conjunta, do índice único de snapshot `active` por fonte e da publicação numa transação.
8. **Proteções.** Lista sem entradas aceitas não publica (`CATALOG_SOURCE_EMPTY`). Retirada acima de 50% exige `allowMassWithdrawal`. Retirar nunca apaga título nem arquivo. Tentativa sem diferença não cria snapshot nem evento; o resultado fica em `last_attempt_*` da fonte.
9. **Chave de oferta por entrada** **[decisão do dono D4]**. Identidade lógica = (fonte, tipo, discriminador). O discriminador é o id do provedor qualificado pelo host quando a forma da URL o dá sem credencial; senão, a tupla normalizada (forma de busca do título, ano, temporada, episódio, intervalo, número absoluto e `tvg-id` canônico quando existir). A tupla tem codificação inequívoca (`<bytes>:<valor>`, ausente `~`), versão de esquema `1` e domínio `HashDomain::CatalogSourceOfferKey`. Nenhum pedaço opaco da URL entra.
10. **Variantes.** Entradas com a mesma chave no mesmo snapshot são variantes da mesma oferta. A chave da variante é um hash dos campos permitidos (host, forma, id público, extensão, transporte, qualidade, idiomas, duração, título e grupo saneados). No máximo 64 por oferta.
11. **Entrada de casamento imutável por linha.** Se o provedor muda o título de um id, a linha viva é retirada e nasce outra; a decisão humana antiga não se aplica sozinha. Conflito dentro do mesmo snapshot vai para revisão, com resultado independente da ordem das linhas.
12. **Adaptador.** A porta `CatalogSourceAdapter` devolve lotes de `CatalogEntry` neutro de formato. O Xtream do P1 implementa a mesma porta e gera as mesmas chaves `provider`.

## Alternativas descartadas

- **Hash da URL como chave.** A URL tem credencial e muda quando a senha muda.
- **`tvg-id` único e ordinal de colisão** (versão 1). Exigem olhar todo o snapshot, mudam com inserções e permutações, e fazem uma decisão humana passar para outra oferta.
- **Fechar versões e marcar retiradas na publicação** (versão 1). A transação final ficava proporcional à diferença, que pode ser a lista inteira.
- **Tabela de estágio com todas as entradas a cada leitura.** Escrita proporcional à lista mesmo sem mudança.
- **FK no ponteiro ativo.** Fecha um ciclo que o backup recusa.
- **Publicar o que deu para ler.** Uma lista truncada faria metade do acervo parecer sem fonte.

## Consequências

- O custo de escrita de uma sincronização é proporcional à diferença; a publicação tem custo fixo.
- Ler exige juntar a fonte em toda consulta de oferta ou variante. Os índices incluem as colunas de vigência.
- A memória da passagem de retiradas é de cerca de 64 MB no teto de 1 milhão de entradas.
- Trocar de host troca a identidade das ofertas `provider`; a guarda de retirada em massa avisa.
- Um token girado dentro da URL não gera variante nova. O P0 não usa a URL de oferta; o P1 relê a fonte antes de agir.
- Mudar o esquema da chave exige `key_version` nova e migração de chaves, com ADR própria.
