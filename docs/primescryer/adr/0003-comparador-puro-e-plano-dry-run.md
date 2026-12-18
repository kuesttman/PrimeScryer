# ADR 0003 — Comparador puro e plano em dry-run

- **Estado:** proposta (`PSC-16`). Aguarda aprovação do dono.
- **Relacionadas:** `PSC-26`, `PSC-27`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 10, 11 e 8.

## Contexto

A pergunta do produto é "o que eu tenho, o que falta e o que a fonte oferece". Um enum único com valores como "possuído", "faltante" e "disponível" mistura fatos independentes: um episódio pode estar presente com qualidade abaixo do cutoff, ter oferta disponível e já estar na fila. Um enum único também tende a tratar "não sei" como "falta". Isso é perigoso quando o root da biblioteca está desmontado, porque o acervo inteiro pareceria faltante.

O Scryer já separa decisão de efeito em Lists: `evaluate` é uma função pura usada pela prévia e pela sincronização (`crates/scryer-application/src/lists/evaluate.rs:64`). Também já tem prévia com fingerprint e recusa por obsolescência em renomeação e mudança de local (`RenamePlan.fingerprint`, `crates/scryer-application/src/library/rename.rs:160`; `PlanConfirmationError::Stale`, `crates/scryer-application/src/location/preview.rs:498`).

A saída do dry-run depende de um gate do dono sobre direitos de aquisição, ainda aberto.

## Decisão

1. **Função pura por dimensões.** `compare(unit, possession, offers, workflow, policy) -> ComparisonVerdict`, sem banco, rede, relógio nem sistema de arquivos. Os fatos são lidos em lote antes da chamada. Seis dimensões independentes: expectativa, posse, qualidade, oferta, elegibilidade e workflow.
2. **Incerteza primeiro.** Root inacessível (ausente, vazio ou ilegível) dá posse `unknown_access`, nunca `absent_confirmed`. O rótulo derivado `uncertain` tem a maior precedência. Arquivo não analisado dá qualidade `insufficient_facts`.
3. **Rótulo derivado só para filtro.** `outcome` é calculado das dimensões por precedência fixa e gravado para servir a índices. A verdade são as dimensões.
4. **Casamento determinístico.** Score do legado (`PSC-15`) com faixas fixas: ≥ 95 sem conflito e com folga ≥ 5 aprova; 80 a 94, ambíguo ou com conflito vai para revisão; < 80 fica sem casamento. Versão `catalog-match-v1`. A IA (P2) só sugere desempate dentro de um item de revisão.
5. **Decisão humana com chave estável.** A revisão é gravada por `(source_id, offer_key)`, com `revision` para concorrência otimista. Ela vale para versões futuras da mesma oferta.
6. **Plano em dry-run.** O plano grava escopo, itens e fingerprint (`HashDomain::CatalogSourcePlan`) sobre os fingerprints de comparação dos itens. Estados: `draft`, `stale`, `expired`, `discarded`. Snapshot novo da fonte ou veredito diferente marca o plano `stale`; 24 h o expiram. Até 2 500 itens.
7. **Sem execução no P0.** Não há estado de execução. Qualquer tentativa recebe `CATALOG_SOURCE_PLAN_EXECUTION_UNAVAILABLE`. Executar exige o gate de direitos de aquisição e uma ADR nova.
8. **Elegibilidade conservadora.** `permitted_by_config` só com `acquisition_mode = permitted` na fonte, transporte `direct_file` e casamento aprovado. HLS, DASH e canal ao vivo nunca são elegíveis.

## Alternativas descartadas

- **Enum único de estado.** Esconde fatos simultâneos e confunde "não sei" com "falta".
- **Comparação dentro do SQL.** Regras de expectativa, cutoff e transporte ficariam duplicadas em dois dialetos e não teriam teste unitário.
- **Score aprovando tudo acima de 80.** Homônimos com anos diferentes seriam casados.
- **Plano sem fingerprint.** O operador poderia aprovar uma lista que mudou depois da prévia.
- **Executar o plano já no P0.** Depende de um gate de direitos ainda aberto e de lógica de aquisição fora deste corte.

## Consequências

- Cada rótulo da tabela de resultados do PRD tem teste unitário próprio sobre fatos sintéticos, sem banco.
- A fila `ps_catalog_comparison_queue` recalcula só unidades sujas; não há varredura do catálogo.
- Um operador com root desmontado vê "incerto", não uma onda de faltantes.
- O plano é um artefato de leitura no P0. O executor do P1 vai recalcular o fingerprint antes de agir e recusar com `CATALOG_SOURCE_PLAN_STALE`.
