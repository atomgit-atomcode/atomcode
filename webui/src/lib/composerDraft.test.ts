import assert from 'node:assert/strict';
import test from 'node:test';
import {draftAttachments, editComposerDraft, emptyComposerDraft, sessionAttachmentIds} from './composerDraft.ts';

test('mixed-session edits remain private after navigating back until the composer is cleared', () => {
  let draft = editComposerDraft(emptyComposerDraft(null), 'a', 'alpha');
  assert.equal(draft.owner,'a');
  draft = editComposerDraft(draft,'b','alpha beta');
  assert.equal(draft.owner,null);
  draft = editComposerDraft(draft,'a','alpha beta gamma');
  assert.equal(draft.owner,null);
  draft = editComposerDraft(draft,'b','');
  draft = editComposerDraft(draft,'b','fresh');
  assert.deepEqual(draft,{...emptyComposerDraft('b'), revision:5, text:'fresh'});
  assert.equal(editComposerDraft(draft,'a','fresh'),draft);
});

test('attachment occurrences have opaque IDs and retain their original session when lists are combined', () => {
  const image = {data:'private image bytes'};
  const a = draftAttachments([image,image],'a');
  const b = draftAttachments([image],'b');
  assert.notEqual(a[0].id,a[1].id);
  assert.deepEqual(sessionAttachmentIds(a,'a'),a.map(entry => entry.id));
  assert.equal(sessionAttachmentIds([...a,...b],'b'),null);
  assert.equal(sessionAttachmentIds([...a,...b],'a'),null);
  assert.deepEqual(sessionAttachmentIds(b,'b'),[b[0].id]);
  assert.match(b[0].id,/^[a-f0-9]{32}$/);
});

test('duplicate session chips keep independent identities across removal, insertion and a UTF-16 offset shift', () => {
  const token = '@[参考](atomcode-session:0123456789abcdef/one)';
  let draft = editComposerDraft(emptyComposerDraft('a'),'a',token+' '+token);
  const [first,second] = draft.references;
  assert.notEqual(first.occurrenceId,second.occurrenceId);
  draft = editComposerDraft(draft,'a',token,0);
  assert.equal(draft.references[0].occurrenceId,second.occurrenceId);
  draft = editComposerDraft(draft,'a','🌱 '+token,3);
  assert.deepEqual(draft.references[0],{...second,start:3,end:3+token.length});
  draft = editComposerDraft(draft,'a','🌱 '+token+' '+token,3+token.length+1);
  assert.equal(draft.references[1].occurrenceId,second.occurrenceId);
  assert.ok(draft.references[0].occurrenceId > second.occurrenceId);
});
