import { t } from '../i18n.js';

export function make<K extends keyof HTMLElementTagNameMap>(
  tag: K, properties: Partial<HTMLElementTagNameMap[K]> = {}, ...children: (Node | string)[]
): HTMLElementTagNameMap[K] {
  const element = Object.assign(document.createElement(tag), properties);
  element.append(...children);
  return element;
}

export const messageOf = (error: unknown): string => error instanceof Error ? error.message : String(error);

interface Field {
  name: string;
  label: string;
  value?: string;
  type?: 'text' | 'url' | 'password';
  required?: boolean;
  /** Names to choose from while typing. */
  names?: string[];
}

interface Question {
  title: string;
  /** Said above the fields. */
  text: string;
  fields: Field[];
  submit: string;
  className?: string;
  /** Done before the dialog closes. What it throws is told in it, and the user can try again. */
  act(values: Record<string, string>): Promise<void>;
}

/** Asks for a few words in a dialog. */
export function askFor({ title, text, fields, submit, className = '', act }: Question): void {
  const status = make('p', { hidden: true });
  status.setAttribute('role', 'alert');
  const send = make('button', { type: 'submit', className: 'btn btn-primary', textContent: submit });
  const cancel = make('button', { type: 'button', className: 'btn btn-secondary', textContent: t('dyn.library.cancel', 'Hủy') });
  const inputs = fields.map(({ name, value = '', type = 'text', required = false }) => make('input', { name, value, type, required, autocomplete: 'off', spellcheck: false }));
  const form = make('form', { method: 'dialog' }, make('h2', { textContent: title }), make('p', { textContent: text }),
    ...fields.map(({ label, names }, index) => {
      const field = make('label', { className: 'field' }, make('span', { className: 'field-label', textContent: label }), inputs[index]);
      if (names?.length) {
        const list = make('datalist', { id: `studio-library-names-${index}` }, ...names.map(name => make('option', { value: name })));
        inputs[index].setAttribute('list', list.id);
        field.append(list);
      }
      return field;
    }), status, make('div', { className: 'studio-library-bar' }, cancel, send));
  const dialog = make('dialog', { className: `studio-library-ask ${className}` }, form);
  dialog.setAttribute('aria-label', title);
  form.addEventListener('submit', async event => {
    event.preventDefault();
    send.disabled = true;
    status.hidden = true;
    try {
      await act(Object.fromEntries(inputs.map(input => [input.name, input.value.trim()])));
      dialog.close();
    } catch (error) {
      status.textContent = messageOf(error);
      status.hidden = false;
    }
    send.disabled = false;
  });
  cancel.addEventListener('click', () => dialog.close());
  dialog.addEventListener('keydown', event => event.stopPropagation());
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}
