# ADR 0003 — Comparador puro e plano em dry-run

- **Estado:** proposta, versão 3 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-26`, `PSC-27`, `PSC-28`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 8, 9 e 12.

## Contexto

A pergunta do produto é "o que eu tenho, o que falta e o que a fonte oferece". A versão 2 mantinha uma fila incremental, uma prova de inventário por varredura, itens de revisão com estados e planos persistidos. A segunda revisão mostrou que a fila podia publicar fatos velhos, que uma varredura de faceta não prova ausência numa unidade e que a promoção e a reabertura de decisões não fechavam. O Scryer já separa decisão de efeito em Lists (`crates/scryer-application/src/lists/evaluate.rs:64`).

## Decisão

1. **Função pura** `compare(offer, local_facts, decision, policy)`, com os fatos lidos em lote. Cinco vereditos: `owned`, `missing`, `version_differs`, `not_in_catalog` e `uncertain`.
2. **"Falta" só diz o que o catálogo afirma.** `missing` significa que o catálogo local não tem agora arquivo vinculado ao alvo. Nada é inferido de varredura, root ou disco. Sem certeza, o veredito é `uncertain`.
3. **Recalcular por inteiro, sem fila.** Depois de cada ativação, e a pedido, a comparação refaz o snapshot ativo em lotes de 1 000, com upsert. O CAS em `comparison_run` descarta um lote de uma rodada cancelada. Mudança no catálogo local não dispara nada: a tela mostra a idade e o botão de recalcular.
4. **Decisão antes da heurística.** Uma linha por `(fonte, offer_key)`: `accept` com alvo, `reject` ou `ignore`. Ela é substituída por upsert e sobrevive aos snapshots e ao arquivamento. O lote de comparação relê as decisões sob a trava da fonte, e decidir atualiza as comparações das ofertas afetadas na mesma transação.
5. **Revisão é consulta.** A fila é `uncertain` sem decisão (`in_review = 1`), e não há tabela de itens.
6. **Plano não persistido.** O dry-run é uma consulta paginada sobre `in_plan = 1` no snapshot ativo. A resposta leva `snapshotId`, `comparisonCompletedAt` e um aviso quando a comparação não está completa. Não há mutation de execução.
7. **Casamento conservador.** Forma de busca do catálogo local e IMDb do `tvg-id`, com até 6 títulos por forma (o sexto vira ambiguidade). A confiança é inteira, e o alvo automático exige 95 ou mais com folga de 5. Sem grafia relaxada e sem anime por número absoluto no P0.

## Alternativas descartadas

- **Fila incremental com revisão de sujeira** (versão 2). Tinha o problema ABA e permitia publicação velha; recalcular tudo é correto por construção.
- **Prova de ausência por varredura de faceta** (versão 2). Não cobre a unidade nem o root atual.
- **Itens de revisão imutáveis com estados** (versão 2). A ordem de promoção e reabertura não fechava; uma linha por chave basta no P0.
- **Plano persistido com fingerprint e expiração.** Exige invalidação a cada ativação; calcular na consulta não envelhece escondido.

## Consequências

- Cada veredito e cada precedência da decisão têm teste unitário sobre fatos sintéticos, sem banco.
- A comparação de uma lista grande leva vários ticks. Até terminar, a resposta mistura duas rodadas do mesmo snapshot e avisa.
- Um operador que corrige o catálogo local precisa pedir o recálculo, ou esperar a próxima sincronização.
- Sair do dry-run exige o gate de direitos de aquisição e ADR nova.
