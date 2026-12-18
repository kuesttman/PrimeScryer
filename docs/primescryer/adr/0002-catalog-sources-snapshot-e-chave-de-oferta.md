# ADR 0002 — Fontes de catálogo, snapshot e chave de oferta

- **Estado:** proposta, versão 3.1 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-25`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 2, 7, 8 e 11.

## Contexto

Uma fonte M3U VOD pode ter centenas de milhares de entradas e muda sem aviso. A versão 2 tentava manter a presença de cada oferta ao longo das gerações: posse com lease, estágio com intervalos de vigência, reidentificação e descarte em etapas. A segunda revisão mostrou que esse desenho tinha corridas de posse, leitores que viam a linha errada e resultados que dependiam da ordem dos lotes. O P0 termina num plano em dry-run e não precisa de nada disso.

## Decisão

1. **Área `catalog_sources`.** Job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`, eventos `CatalogSource*`.
2. **Um snapshot por sincronização**, com os estados `building`, `active`, `superseded` e `failed`, que só andam para a frente. Índices únicos parciais garantem no máximo um `active` e um `building` por fonte.
3. **Exclusão mútua sem lease.** Um ponto de entrada único, uma trava em processo por fonte, o índice `one_building` e uma recuperação obrigatória na partida: todo `building` vira `failed`, e enquanto isso não termina a área recusa sincronizações (`CATALOG_SOURCE_RECOVERY_PENDING`). A premissa de instância única é a do upstream (`crates/scryer-application/src/services/guards.rs:324`). Se ela falhar, todo lote e terminal confere `status = 'building'` sob a trava da fonte, e o pior caso é uma sincronização perdida.
4. **Ofertas pertencem a um snapshot.** Não há vigência entre gerações. A ativação é uma transação curta (`active → superseded`, `building → active`), e as ofertas dos snapshots antigos são podadas em lotes, em rodízio por fonte. Ficam os resumos dos 30 snapshots mais recentes por fonte. O terminal de falha só grava fonte, agenda e evento se a sua própria transição venceu.
5. **Leitura numa instrução.** Cada página lê o estado do snapshot ativo e as linhas na mesma instrução, inclusive quando vem vazia. O cursor leva o `snapshot_id` (e, nas listas de comparação, o `comparison_run`).
6. **Chave textual e fraca** **[decisão do dono D4, pendente]**. `offer_key` é o hash de `kind`, título normalizado, ano, temporada, episódio e `tvg-id` canônico, com `key_version` 1. Nada da URL entra. Duplicatas no mesmo snapshot recebem `duplicate_ordinal`, e nada se herda pela ordem.
7. **Sem exclusão de fonte no P0.** Arquivar tira a fonte da sincronização, da comparação e do plano na hora, e preserva as decisões.
8. **Proteções.** Lista vazia ou truncada não ativa. Queda acima de 50% exige `allowMassWithdrawal`. Retirar uma oferta nunca apaga título nem arquivo.

## Alternativas descartadas

- **Posse com token e lease** (versão 2). Exige relógio confiável, renovação e takeover, e a revisão achou corridas. A instância única já existe no upstream.
- **Presença com intervalos de vigência** (versão 2). Um estágio visível pela metade e uma reidentificação dependente da ordem.
- **Identidade pelo ID do provedor ou pela URL.** Deriva de dados que podem carregar segredo.
- **Pular a ativação quando o conteúdo é igual.** É economia, não correção; fica adiado.

## Consequências

- Cada sincronização regrava as ofertas e dispara uma comparação completa. O custo é linear no tamanho da lista e limitado por lotes.
- Uma decisão vale para toda entrada com a mesma chave. Homônimos sem ano e sem `tvg-id` compartilham decisão, e um título corrigido pelo provedor perde a decisão anterior. A tela mostra os dois títulos.
- `key_fingerprint` mede só igualdade de chaves e multiplicidades e não decide nada. Usá-lo para pular a regravação exigiria incluir os campos textuais saneados que a comparação usa.
- Mudar a fórmula da chave exige `key_version` nova e ADR própria.
