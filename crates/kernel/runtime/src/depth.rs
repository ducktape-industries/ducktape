//! Counts a run's call depth inside the module: each defined function charges its frame's cost on
//! entry, refunds it on exit, and traps as a stack overflow when too little is left. With
//! `Bulk::Charged` an instruction that moves a length it chose pays for that length first.

use std::convert::Infallible;

use wasm_encoder::reencode::{self, Reencode};
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, ElementSection, EntityType, ExportSection, Function,
    GlobalSection, GlobalType, ImportSection, Instruction, Module, RawSection, StartSection,
    TableSection, TypeSection, ValType,
};
use wasmparser::{
    BinaryReaderError, CompositeInnerType, FuncValidator, FuncValidatorAllocations, FunctionBody,
    Operator, Parser, Payload, TypeRef, ValidPayload, Validator, ValidatorResources,
};

use crate::kept;

pub const DEPTH_UNITS: u32 = 65_536;
pub(crate) const EXHAUSTED_MODULE: &str = "ducktape";
pub(crate) const EXHAUSTED_NAME: &str = "stack_exhausted";
pub(crate) const MOVED_NAME: &str = "bytes_moved";
const UNCHARGED_BYTES: i64 = 256;
const PAGE_BYTES: i64 = 64 << 10;
const ELEMENT_BYTES: i64 = 8;
const THIS_FILE: &str = include_str!("depth.rs");
const MEASURING: &str = concat!(
    include_str!("frames.rs"),
    include_str!("frames/x86_64.rs"),
    include_str!("frames/aarch64.rs"),
);
const MANIFEST: &str = include_str!("../Cargo.toml");
const REWRITERS: [&str; 2] = ["wasm-encoder", "wasmparser"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bulk {
    Free,
    Charged,
}

impl Bulk {
    fn imports(self) -> u32 {
        match self {
            Bulk::Free => 1,
            Bulk::Charged => 2,
        }
    }
}

struct Moved {
    wide: bool,
    unit: i64,
}

/// A code that counts its depth, and what each function it defines charges for it.
pub(crate) struct Counted {
    pub(crate) wasm: Vec<u8>,
    pub(crate) charges: Charges,
}

pub(crate) struct Charges {
    imported_functions: u32,
    defined: Vec<u32>,
}

impl Charges {
    pub(crate) fn of(&self, function: u32) -> Option<u32> {
        let defined = function.checked_sub(self.imported_functions)?;
        self.defined.get(defined as usize).copied()
    }
}

pub(crate) struct Unreadable;

impl From<BinaryReaderError> for Unreadable {
    fn from(_: BinaryReaderError) -> Unreadable {
        Unreadable
    }
}

impl From<reencode::Error<Infallible>> for Unreadable {
    fn from(_: reencode::Error<Infallible>) -> Unreadable {
        Unreadable
    }
}

struct Signature {
    params: u32,
    results: Vec<wasmparser::ValType>,
}

#[derive(Default)]
struct Survey {
    signatures: Vec<Option<Signature>>,
    imported_functions: u32,
    imported_globals: u32,
    defined_globals: u32,
    defined_types: Vec<u32>,
    wide_memories: Vec<bool>,
    wide_tables: Vec<bool>,
    costs: Vec<u32>,
    moves: Vec<bool>,
}

impl Survey {
    fn of(bytes: &[u8]) -> Result<Survey, Unreadable> {
        let mut survey = Survey::default();
        let mut validator = Validator::new();
        for payload in Parser::new(0).parse_all(bytes) {
            let payload = payload?;
            let valid = validator.payload(&payload)?;
            match payload {
                Payload::TypeSection(reader) => survey.read_types(reader)?,
                Payload::ImportSection(reader) => survey.read_imports(reader)?,
                Payload::GlobalSection(reader) => survey.defined_globals = reader.count(),
                Payload::MemorySection(reader) => {
                    for memory in reader {
                        survey.wide_memories.push(memory?.memory64);
                    }
                }
                Payload::TableSection(reader) => {
                    for table in reader {
                        survey.wide_tables.push(table?.ty.table64);
                    }
                }
                Payload::FunctionSection(reader) => {
                    survey.defined_types = reader.into_iter().collect::<Result<_, _>>()?
                }
                _ => {}
            }
            if let ValidPayload::Func(function, body) = valid {
                let validator = function.into_validator(FuncValidatorAllocations::default());
                let at = survey.costs.len();
                let params = survey
                    .signature_of(at)
                    .map_or(0, |signature| signature.params);
                survey.costs.push(frame_cost(validator, &body, params)?);
                let mut moves = false;
                for operator in body.get_operators_reader()? {
                    moves |= survey.moved(&operator?).is_some();
                }
                survey.moves.push(moves);
            }
        }
        Ok(survey)
    }

    fn moved(&self, operator: &Operator<'_>) -> Option<Moved> {
        let memory = |index: u32| self.wide_memories.get(index as usize) == Some(&true);
        let table = |index: u32| self.wide_tables.get(index as usize) == Some(&true);
        let (wide, unit) = match operator {
            Operator::MemoryCopy { dst_mem, src_mem } => (memory(*dst_mem) && memory(*src_mem), 1),
            Operator::MemoryFill { mem } => (memory(*mem), 1),
            Operator::MemoryInit { .. } => (false, 1),
            Operator::MemoryGrow { mem } => (memory(*mem), PAGE_BYTES),
            Operator::TableCopy {
                dst_table,
                src_table,
            } => (table(*dst_table) && table(*src_table), ELEMENT_BYTES),
            Operator::TableFill { table: index } | Operator::TableGrow { table: index } => {
                (table(*index), ELEMENT_BYTES)
            }
            Operator::TableInit { .. } => (false, ELEMENT_BYTES),
            _ => return None,
        };
        Some(Moved { wide, unit })
    }

    fn read_types(&mut self, reader: wasmparser::TypeSectionReader<'_>) -> Result<(), Unreadable> {
        for group in reader {
            for sub_type in group?.into_types() {
                let signature = match &sub_type.composite_type.inner {
                    CompositeInnerType::Func(func) => Some(Signature {
                        params: func.params().len() as u32,
                        results: func.results().to_vec(),
                    }),
                    _ => None,
                };
                self.signatures.push(signature);
            }
        }
        Ok(())
    }

    fn read_imports(
        &mut self,
        reader: wasmparser::ImportSectionReader<'_>,
    ) -> Result<(), Unreadable> {
        for import in reader.into_imports() {
            match import?.ty {
                TypeRef::Func(_) => self.imported_functions += 1,
                TypeRef::Global(_) => self.imported_globals += 1,
                TypeRef::Memory(memory) => self.wide_memories.push(memory.memory64),
                TypeRef::Table(table) => self.wide_tables.push(table.table64),
                _ => {}
            }
        }
        Ok(())
    }

    fn signature_of(&self, defined: usize) -> Option<&Signature> {
        let type_index = *self.defined_types.get(defined)?;
        self.signatures.get(type_index as usize)?.as_ref()
    }
}

fn frame_cost(
    mut validator: FuncValidator<ValidatorResources>,
    body: &FunctionBody<'_>,
    params: u32,
) -> Result<u32, Unreadable> {
    let mut locals = body.get_locals_reader()?;
    let mut declared_locals = 0u64;
    for _ in 0..locals.get_count() {
        let at = locals.original_position();
        let (count, ty) = locals.read()?;
        validator.define_locals(at as _, count, ty)?;
        declared_locals += u64::from(count);
    }
    let mut operators = body.get_operators_reader()?;
    let mut deepest_operand_stack = 0u32;
    while !operators.eof() {
        let at = operators.original_position();
        let operator = operators.read()?;
        validator.op(at as _, &operator)?;
        deepest_operand_stack = deepest_operand_stack.max(validator.operand_stack_height());
    }
    let cost = 1 + u64::from(params) + declared_locals + u64::from(deepest_operand_stack);
    Ok(u32::try_from(cost).unwrap_or(u32::MAX))
}

struct Shift {
    imported_functions: u32,
    added_imports: u32,
}

impl Reencode for Shift {
    type Error = Infallible;

    fn function_index(&mut self, func: u32) -> Result<u32, reencode::Error<Infallible>> {
        let defined = func >= self.imported_functions;
        Ok(match defined {
            true => func + self.added_imports,
            false => func,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Import,
    Function,
    Table,
    Memory,
    Tag,
    Global,
    Export,
    Start,
    Element,
    DataCount,
    Code,
    Data,
}

struct Counter {
    shift: Shift,
    survey: Survey,
    module: Module,
    bulk: Bulk,
    exhausted_type: u32,
    result_types: Vec<(Vec<wasmparser::ValType>, u32)>,
    import_pending: bool,
    global_pending: bool,
    code: Option<(CodeSection, u32)>,
    defined_at: usize,
}

pub(crate) fn rewriting(bulk: Option<Bulk>) -> String {
    named(MANIFEST, bulk)
}

fn named(manifest: &str, bulk: Option<Bulk>) -> String {
    match bulk {
        None => "whole".to_owned(),
        Some(bulk) => {
            let releases = releases(manifest).join("\n");
            kept::digest(format!("{THIS_FILE}{MEASURING}{releases}{bulk:?}").as_bytes())
        }
    }
}

fn releases(manifest: &str) -> Vec<&str> {
    let names_a_rewriter = |line: &&str| {
        let name = line.split_once(" = ").map(|(name, _)| name);
        name.is_some_and(|name| REWRITERS.contains(&name))
    };
    manifest.lines().filter(names_a_rewriter).collect()
}

pub(crate) fn counted(bytes: &[u8], bulk: Bulk) -> Result<Counted, Unreadable> {
    let survey = Survey::of(bytes)?;
    let charges = Charges {
        imported_functions: survey.imported_functions + bulk.imports(),
        defined: survey.costs.clone(),
    };
    let defines_no_function = survey.costs.is_empty();
    if defines_no_function {
        let wasm = bytes.to_vec();
        return Ok(Counted { wasm, charges });
    }
    let exhausted_type = survey.signatures.len() as u32;
    let mut result_types: Vec<(Vec<wasmparser::ValType>, u32)> = Vec::new();
    for defined in 0..survey.costs.len() {
        let results = survey
            .signature_of(defined)
            .map(|signature| signature.results.clone())
            .unwrap_or_default();
        let needs_a_type = results.len() > 1;
        let known = result_types.iter().any(|(known, _)| *known == results);
        let new_result_type = needs_a_type && !known;
        if new_result_type {
            let index = exhausted_type + 1 + result_types.len() as u32;
            result_types.push((results, index));
        }
    }
    let mut counter = Counter {
        shift: Shift {
            imported_functions: survey.imported_functions,
            added_imports: bulk.imports(),
        },
        survey,
        module: Module::new(),
        bulk,
        exhausted_type,
        result_types,
        import_pending: true,
        global_pending: true,
        code: None,
        defined_at: 0,
    };
    for payload in Parser::new(0).parse_all(bytes) {
        counter.payload(bytes, payload?)?;
    }
    let wasm = counter.module.finish();
    Ok(Counted { wasm, charges })
}

impl Counter {
    fn left(&self) -> u32 {
        self.survey.imported_globals + self.survey.defined_globals
    }

    fn exhausted(&self) -> u32 {
        self.survey.imported_functions
    }

    fn moving(&self) -> u32 {
        self.exhausted() + 1
    }

    fn moved_type(&self) -> u32 {
        self.exhausted_type + 1 + self.result_types.len() as u32
    }

    fn payload(&mut self, bytes: &[u8], payload: Payload<'_>) -> Result<(), Unreadable> {
        match payload {
            Payload::Version { .. } => Ok(()),
            Payload::TypeSection(reader) => self.types(reader),
            Payload::ImportSection(reader) => self.imports(reader),
            Payload::FunctionSection(_) => self.raw(Place::Function, bytes, &payload),
            Payload::TableSection(reader) => self.tables(reader),
            Payload::MemorySection(_) => self.raw(Place::Memory, bytes, &payload),
            Payload::TagSection(_) => self.raw(Place::Tag, bytes, &payload),
            Payload::GlobalSection(reader) => self.globals(reader),
            Payload::ExportSection(reader) => self.exports(reader),
            Payload::StartSection { func, .. } => self.start(func),
            Payload::ElementSection(reader) => self.elements(reader),
            Payload::DataCountSection { .. } => self.raw(Place::DataCount, bytes, &payload),
            Payload::CodeSectionStart { count, .. } => self.code_start(count),
            Payload::CodeSectionEntry(body) => self.body(body),
            Payload::DataSection(_) => self.raw(Place::Data, bytes, &payload),
            Payload::CustomSection(_) => Ok(()),
            Payload::End(_) => {
                self.before(Place::Data);
                self.flush_global();
                Ok(())
            }
            _ => Err(Unreadable),
        }
    }

    fn before(&mut self, place: Place) {
        let import_is_due = self.import_pending && place > Place::Import;
        if import_is_due {
            let mut imports = ImportSection::new();
            self.add_exhausted(&mut imports);
            self.module.section(&imports);
        }
        let global_is_due = place > Place::Global;
        if global_is_due {
            self.flush_global();
        }
    }

    fn flush_global(&mut self) {
        if !self.global_pending {
            return;
        }
        let mut globals = GlobalSection::new();
        self.add_left(&mut globals);
        self.module.section(&globals);
    }

    fn add_exhausted(&mut self, imports: &mut ImportSection) {
        imports.import(
            EXHAUSTED_MODULE,
            EXHAUSTED_NAME,
            EntityType::Function(self.exhausted_type),
        );
        if self.bulk == Bulk::Charged {
            let moved = EntityType::Function(self.moved_type());
            imports.import(EXHAUSTED_MODULE, MOVED_NAME, moved);
        }
        self.import_pending = false;
    }

    fn add_left(&mut self, globals: &mut GlobalSection) {
        let left = GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        };
        globals.global(left, &ConstExpr::i32_const(DEPTH_UNITS as i32));
        self.global_pending = false;
    }

    fn raw(&mut self, place: Place, bytes: &[u8], payload: &Payload<'_>) -> Result<(), Unreadable> {
        self.before(place);
        let (id, range) = payload.as_section().ok_or(Unreadable)?;
        let data = bytes
            .get(range.start as usize..range.end as usize)
            .ok_or(Unreadable)?;
        self.module.section(&RawSection { id, data });
        Ok(())
    }

    fn types(&mut self, reader: wasmparser::TypeSectionReader<'_>) -> Result<(), Unreadable> {
        let mut types = TypeSection::new();
        self.shift.parse_type_section(&mut types, reader)?;
        types
            .ty()
            .function(Vec::<ValType>::new(), Vec::<ValType>::new());
        for (results, _) in &self.result_types {
            let results: Vec<ValType> = results
                .iter()
                .map(|ty| self.shift.val_type(*ty))
                .collect::<Result<_, _>>()?;
            types.ty().function(Vec::<ValType>::new(), results);
        }
        if self.bulk == Bulk::Charged {
            types.ty().function([ValType::I64], Vec::<ValType>::new());
        }
        self.module.section(&types);
        Ok(())
    }

    fn imports(&mut self, reader: wasmparser::ImportSectionReader<'_>) -> Result<(), Unreadable> {
        let mut imports = ImportSection::new();
        self.shift.parse_import_section(&mut imports, reader)?;
        self.add_exhausted(&mut imports);
        self.module.section(&imports);
        Ok(())
    }

    fn tables(&mut self, reader: wasmparser::TableSectionReader<'_>) -> Result<(), Unreadable> {
        self.before(Place::Table);
        let mut tables = TableSection::new();
        self.shift.parse_table_section(&mut tables, reader)?;
        self.module.section(&tables);
        Ok(())
    }

    fn globals(&mut self, reader: wasmparser::GlobalSectionReader<'_>) -> Result<(), Unreadable> {
        self.before(Place::Global);
        let mut globals = GlobalSection::new();
        self.shift.parse_global_section(&mut globals, reader)?;
        self.add_left(&mut globals);
        self.module.section(&globals);
        Ok(())
    }

    fn exports(&mut self, reader: wasmparser::ExportSectionReader<'_>) -> Result<(), Unreadable> {
        self.before(Place::Export);
        let mut exports = ExportSection::new();
        self.shift.parse_export_section(&mut exports, reader)?;
        self.module.section(&exports);
        Ok(())
    }

    fn start(&mut self, func: u32) -> Result<(), Unreadable> {
        self.before(Place::Start);
        let function_index = self.shift.function_index(func)?;
        self.module.section(&StartSection { function_index });
        Ok(())
    }

    fn elements(&mut self, reader: wasmparser::ElementSectionReader<'_>) -> Result<(), Unreadable> {
        self.before(Place::Element);
        let mut elements = ElementSection::new();
        self.shift.parse_element_section(&mut elements, reader)?;
        self.module.section(&elements);
        Ok(())
    }

    fn code_start(&mut self, count: u32) -> Result<(), Unreadable> {
        self.before(Place::Code);
        self.code = Some((CodeSection::new(), count));
        Ok(())
    }

    fn body(&mut self, body: FunctionBody<'_>) -> Result<(), Unreadable> {
        let defined = self.defined_at;
        self.defined_at += 1;
        let cost = *self.survey.costs.get(defined).ok_or(Unreadable)?;
        let wrapper = self.wrapper_type(defined)?;
        let moves = self.survey.moves.get(defined) == Some(&true);
        let charged = moves && self.bulk == Bulk::Charged;
        let params = self
            .survey
            .signature_of(defined)
            .map_or(0, |signature| signature.params);
        let function = self.counted_body(&body, cost, wrapper, charged.then_some(params))?;
        let (code, count) = self.code.as_mut().ok_or(Unreadable)?;
        code.function(&function);
        let last_body = self.defined_at as u32 == *count;
        if last_body {
            let (code, _) = self.code.take().ok_or(Unreadable)?;
            self.module.section(&code);
        }
        Ok(())
    }

    fn wrapper_type(&mut self, defined: usize) -> Result<BlockType, Unreadable> {
        let results = self
            .survey
            .signature_of(defined)
            .map(|signature| signature.results.clone())
            .unwrap_or_default();
        Ok(match results.as_slice() {
            [] => BlockType::Empty,
            [single] => BlockType::Result(self.shift.val_type(*single)?),
            _ => {
                let (_, index) = self
                    .result_types
                    .iter()
                    .find(|(known, _)| *known == results)
                    .ok_or(Unreadable)?;
                BlockType::FunctionType(*index)
            }
        })
    }

    fn counted_body(
        &mut self,
        body: &FunctionBody<'_>,
        cost: u32,
        wrapper: BlockType,
        charged_past_params: Option<u32>,
    ) -> Result<Function, Unreadable> {
        let mut locals = Vec::new();
        let mut declared = 0;
        for local in body.get_locals_reader()? {
            let (count, ty) = local?;
            declared += count;
            locals.push((count, self.shift.val_type(ty)?));
        }
        let length = charged_past_params.map(|params| params + declared);
        if length.is_some() {
            locals.push((1, ValType::I64));
        }
        let mut function = Function::new(locals);
        let left = self.left();
        let charge = cost as i32;
        for instruction in [
            Instruction::GlobalGet(left),
            Instruction::I32Const(charge),
            Instruction::I32LtU,
            Instruction::If(BlockType::Empty),
            Instruction::Call(self.exhausted()),
            Instruction::End,
            Instruction::GlobalGet(left),
            Instruction::I32Const(charge),
            Instruction::I32Sub,
            Instruction::GlobalSet(left),
            Instruction::Block(wrapper),
        ] {
            function.instruction(&instruction);
        }
        let mut open_blocks = 0u32;
        let mut operators = body.get_operators_reader()?;
        while !operators.eof() {
            let operator = operators.read()?;
            if let (Some(length), Some(moved)) = (length, self.survey.moved(&operator)) {
                charge_length(&mut function, &moved, length, self.moving());
            }
            match operator {
                Operator::Block { .. }
                | Operator::Loop { .. }
                | Operator::If { .. }
                | Operator::TryTable { .. } => {
                    open_blocks += 1;
                    function.instruction(&self.shift.instruction(operator)?);
                }
                Operator::Return => {
                    function.instruction(&Instruction::Br(open_blocks));
                }
                Operator::End => {
                    let ends_the_function = open_blocks == 0;
                    match ends_the_function {
                        true => refund(&mut function, left, charge),
                        false => {
                            open_blocks -= 1;
                            function.instruction(&Instruction::End);
                        }
                    }
                }
                operator => {
                    function.instruction(&self.shift.instruction(operator)?);
                }
            }
        }
        Ok(function)
    }
}

fn charge_length(function: &mut Function, moved: &Moved, length: u32, moving: u32) {
    if !moved.wide {
        function.instruction(&Instruction::I64ExtendI32U);
    }
    for instruction in [
        Instruction::LocalTee(length),
        Instruction::I64Const(UNCHARGED_BYTES / moved.unit),
        Instruction::I64GtU,
        Instruction::If(BlockType::Empty),
        Instruction::LocalGet(length),
        Instruction::I64Const(moved.unit),
        Instruction::I64Mul,
        Instruction::Call(moving),
        Instruction::End,
        Instruction::LocalGet(length),
    ] {
        function.instruction(&instruction);
    }
    if !moved.wide {
        function.instruction(&Instruction::I32WrapI64);
    }
}

fn refund(function: &mut Function, left: u32, charge: i32) {
    for instruction in [
        Instruction::End,
        Instruction::GlobalGet(left),
        Instruction::I32Const(charge),
        Instruction::I32Add,
        Instruction::GlobalSet(left),
        Instruction::End,
    ] {
        function.instruction(&instruction);
    }
}

#[cfg(test)]
mod tests;
